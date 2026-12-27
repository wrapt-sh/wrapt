//! The per-collection field registry (ADR-0004 D14): what a collection exposes to queries.
//!
//! A registry is built once, in code, with [`FieldRegistry::builder`]. Everything that ends up
//! in SQL (table, alias, columns, field expressions, text-search expressions) is a
//! `&'static str`, so it can only come from the module's own source, never from a request.
//! Construction checks the names and the type rules, so a registry that builds is safe to
//! compile queries against.

use wrapt_core::query::SortDir;
use wrapt_core::refs::Prefix;

use super::relative::Relative;

/// The reserved field name for link conditions (`linked has {kind, ref}`).
pub const LINKED: &str = "linked";

/// The type of a queryable field; it decides the operators and the values (ADR-0004 D14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    /// Free text: `eq`, `neq`, `contains`, `starts_with`.
    Text,
    /// One of the declared values, in group order: `eq`, `neq`, `in`, `not_in`.
    Enum(&'static [&'static str]),
    /// A 64-bit integer: `eq`, `lt`, `lte`, `gt`, `gte`, `between`.
    Number,
    /// An exact PostgreSQL numeric value, supplied as a JSON number: as `Number`.
    Decimal,
    /// A calendar date (`YYYY-MM-DD`): as `Number`.
    Date,
    /// A point in time (RFC 3339): as `Number`.
    Instant,
    /// A user id (or `@me`): `eq`, `neq`, `in`, `not_in`.
    User,
    /// A reference to an entity with one of the prefixes, stored as the entity's uuid:
    /// `eq`, `neq`, `in`, `not_in`.
    Ref {
        /// The allowed key prefixes, e.g. `["GD"]`.
        prefixes: &'static [&'static str],
    },
    /// An opaque UUID of another module's entity (never a key or `@me`): `eq`, `neq`, `in`,
    /// `not_in`. Groupable, not sortable.
    Id,
    /// An array of strings: `contains_any`, `contains_all`, `contains_none`, `is_empty`.
    TextArray,
    /// A boolean: `eq`, `neq`. Not sortable or groupable.
    Bool,
}

impl FieldType {
    /// Whether a field of this type may be sorted on (everything but arrays, refs, ids and bools).
    #[must_use]
    pub const fn can_sort(self) -> bool {
        !matches!(
            self,
            Self::TextArray | Self::Ref { .. } | Self::Bool | Self::Id
        )
    }

    /// Whether a field of this type may be grouped by (enum, number, date, user and id).
    #[must_use]
    pub const fn can_group(self) -> bool {
        matches!(
            self,
            Self::Enum(_) | Self::Number | Self::Date | Self::User | Self::Id
        )
    }
}

/// One queryable field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The name clients use: `[a-z][a-z0-9_]*` or `custom.<identifier>` with the same grammar.
    pub name: &'static str,
    /// The type.
    pub ty: FieldType,
    /// The SQL expression that reads the value, written with the registry's alias (`w.title`).
    /// Filter-only expressions may use `{visible:alias}` for the viewer's Content predicate
    /// and `{me}` for the request's user id, or `{date:<relative>}` for a local date.
    /// Placeholders are bound during compilation.
    pub sql: &'static str,
    /// Whether the expression can be null (enables `is_null`).
    pub nullable: bool,
    /// Whether results may be sorted by it.
    pub sortable: bool,
    /// Whether results may be grouped by it.
    pub groupable: bool,
    /// An optional lateral source of group keys, independent of the filter's field type.
    pub group_source: Option<GroupSource>,
    /// For a `TextArray` field: how `contains_any`, `contains_all` and `contains_none` are
    /// written as `EXISTS` probes instead of `expression && ARRAY[..]`.
    pub contains_sql: Option<ContainsSql>,
    /// Opt-in: the field reads one key of a jsonb column whose values the write path always
    /// validates, so positive filters may compile to containment on the bare column.
    pub jsonb_key: Option<JsonbKey>,
}

/// The jsonb column and key behind a field, for containment filters a GIN index can serve.
///
/// Only a field whose stored values are always strings (`Enum`, `Text`, `TextArray` items) or
/// booleans qualifies; a field that may hold anything else (hidden or unvalidated values) must
/// not carry it, because text extraction and containment differ on a number such as `[1]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonbKey {
    /// The jsonb column, written with the registry's alias (`t.custom`).
    pub column: &'static str,
    /// The key in the object (`kind`): lower-case identifier characters only.
    pub key: &'static str,
}

/// Static pieces of an `EXISTS` probe over the rows behind an array field (PF-03). For one
/// value the compiler writes `{prefix}{value} = $v AND {lowered} = lower($v){suffix}`: the exact
/// comparison keeps the array operators' semantics, the lowercased predicate lets the planner
/// start from an index on `lower(..)`. The strings carry no placeholders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainsSql {
    /// Starts with `EXISTS(SELECT ... WHERE <correlation> AND ` and ends before the predicate.
    pub prefix: &'static str,
    /// Closes the probe, normally `)`.
    pub suffix: &'static str,
    /// The column that holds the value, compared exactly (`l.name`).
    pub value: &'static str,
    /// The index-driving lowercased expression of the same column (`lower(l.name)`).
    pub lowered: &'static str,
}

/// A parenthesized SELECT written with the registry's alias. It yields `v` (the key) and,
/// when ordered, `o` (the order). Zero rows put the item in the null group; multiple rows
/// put it in each group. Keys and their order values must be consistent across items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupSource {
    /// The static SELECT; supports `{visible:<alias>}`, `{me}` and `{date:<relative>}`.
    pub sql: &'static str,
    /// The key's type: enum, number, date, user or text.
    pub key: FieldType,
    /// Whether the source also yields the `o` column used to order non-enum groups.
    pub ordered: bool,
}

impl Field {
    /// A non-null field that is neither sortable nor groupable.
    #[must_use]
    pub const fn new(name: &'static str, ty: FieldType, sql: &'static str) -> Self {
        Self {
            name,
            ty,
            sql,
            nullable: false,
            sortable: false,
            groupable: false,
            group_source: None,
            contains_sql: None,
            jsonb_key: None,
        }
    }

    /// Opts the field into containment filters on `column` for `key` (`eq`, `in`, `contains_any`,
    /// `contains_all`, and `eq true` on a bool): `column @> {"key": value}`, which a GIN index on
    /// the column can serve. `eq true` emits `{"key": true}` OR `{"key": "true"}`, so a legacy
    /// string "true" still matches as it did with `->>'key' = 'true'`. Every other operator keeps the field's expression. Only for fields
    /// whose values the write path always validates as strings or booleans. A definition that gains
    /// `visible_if` (validation then skips the hidden value) or changes type makes the hint unsafe;
    /// the guard tests of the tasks and CRM suites catch that for the shipped seeds.
    #[must_use]
    pub const fn jsonb_key(mut self, column: &'static str, key: &'static str) -> Self {
        self.jsonb_key = Some(JsonbKey { column, key });
        self
    }

    /// Writes the array operators as `EXISTS` probes; `TextArray` fields only.
    #[must_use]
    pub const fn contains_sql(mut self, template: ContainsSql) -> Self {
        self.contains_sql = Some(template);
        self
    }

    /// Marks the field nullable.
    #[must_use]
    pub const fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }

    /// Marks the field sortable.
    #[must_use]
    pub const fn sortable(mut self) -> Self {
        self.sortable = true;
        self
    }

    /// Marks the field groupable.
    #[must_use]
    pub const fn groupable(mut self) -> Self {
        self.groupable = true;
        self
    }

    /// Groups through a lateral SELECT yielding `v`, and `o` when `ordered`.
    #[must_use]
    pub const fn group_lateral(mut self, sql: &'static str, key: FieldType, ordered: bool) -> Self {
        self.groupable = true;
        self.group_source = Some(GroupSource { sql, key, ordered });
        self
    }

    pub(super) const fn group_key_type(self) -> FieldType {
        match self.group_source {
            Some(source) => source.key,
            None => self.ty,
        }
    }
}

/// The table's lifecycle columns (ADR-0003 "archive vs delete"), as SQL expressions.
///
/// The compiler always adds `<deleted_at> IS NULL`, and `<archived_at> IS NULL` unless the
/// query has a condition on a field whose expression is `archived_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lifecycle {
    /// The archive timestamp column (`w.archived_at`).
    pub archived_at: Option<&'static str>,
    /// The trash timestamp column (`w.deleted_at`).
    pub deleted_at: Option<&'static str>,
}

/// One key of the default sort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultSort {
    /// The sortable field.
    pub field: &'static str,
    /// The direction.
    pub dir: SortDir,
}

/// Why a registry could not be built; a programming error in the module that builds it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The table is not `schema.table` of plain identifiers.
    #[error("invalid table `{0}`: expected `schema.table` of lower-case identifiers")]
    InvalidTable(String),
    /// The alias is not `[a-z_][a-z0-9_]*`.
    #[error("invalid alias `{0}`: expected [a-z_][a-z0-9_]*")]
    InvalidAlias(String),
    /// A column is missing or is not `<alias>.<identifier>`.
    #[error("invalid column `{0}`: expected `<alias>.<identifier>`")]
    InvalidColumn(String),
    /// A field name is neither a plain identifier nor `custom.<identifier>`.
    #[error("invalid field name `{0}`: expected [a-z][a-z0-9_]* or custom.<identifier>")]
    InvalidName(String),
    /// Two fields share a name.
    #[error("duplicate field `{0}`")]
    DuplicateField(String),
    /// The name is reserved (`linked`).
    #[error("the field name `{0}` is reserved")]
    ReservedName(String),
    /// A sortable flag on a type that cannot be sorted, or a default sort on such a field.
    #[error("field `{0}` cannot be sortable: its type does not sort")]
    NotSortable(String),
    /// A groupable flag on a type that cannot be grouped.
    #[error("field `{0}` cannot be groupable: its type does not group")]
    NotGroupable(String),
    /// A default sort names a field that does not exist.
    #[error("the default sort names unknown field `{0}`")]
    UnknownDefaultSort(String),
    /// An enum without values, with a repeated value, or a ref without valid prefixes.
    #[error("field `{field}`: {reason}")]
    InvalidType {
        /// The field.
        field: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// An empty SQL expression.
    #[error("field `{0}` has an empty SQL expression")]
    EmptyExpression(String),
    /// A field expression contains an unknown or malformed placeholder.
    #[error("field `{field}` has an invalid SQL placeholder: {reason}")]
    InvalidPlaceholder {
        /// The field containing the placeholder.
        field: String,
        /// The invalid placeholder's rule.
        reason: &'static str,
    },
    /// A viewer-scoped expression must only be used as a filter.
    #[error("field `{0}` with viewer-scoped placeholders cannot be sortable or groupable")]
    ScopedOrdering(String),
    /// A group source is empty or is not parenthesized.
    #[error("field `{0}` needs a non-empty parenthesized SELECT as its group source")]
    InvalidGroupSource(String),
    /// A `contains_sql` template on a field that is not a text array, or with an empty part or a
    /// placeholder.
    #[error("field `{0}` has an invalid contains_sql template")]
    InvalidContainsSql(String),
    /// A jsonb key hint on a type it does not fit, on a column outside the alias, with a key that
    /// is not a plain identifier, or on an enum whose values look like numbers, booleans or null.
    #[error("field `{0}` has an invalid jsonb key hint")]
    InvalidJsonbKey(String),
}

fn ident(s: &str, allow_leading_digit: bool) -> bool {
    let mut bytes = s.bytes();
    let first = bytes.next();
    let first_ok = first.is_some_and(|b| {
        b.is_ascii_lowercase() || b == b'_' || (allow_leading_digit && b.is_ascii_digit())
    });
    first_ok
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(super) fn field_name(s: &str) -> bool {
    let s = s.strip_prefix("custom.").unwrap_or(s);
    s.bytes().next().is_some_and(|b| b.is_ascii_lowercase()) && ident(s, false)
}

/// Parts of a static SQL expression, with placeholders outside SQL literals and comments.
pub(super) enum ExpressionPart<'a> {
    Sql(&'a str),
    Visible(&'a str),
    Me,
    Date(Relative),
}

/// Uses the same parser for registry checks and expansion, so an accepted placeholder cannot
/// reach the compiler as unchecked SQL. Quoted SQL text (including `'{}'` arrays) stays literal.
pub(super) fn expression_parts(sql: &str) -> Result<Vec<ExpressionPart<'_>>, &'static str> {
    let bytes = sql.as_bytes();
    let (mut start, mut i) = (0, 0);
    let mut parts = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                let escaped = quote == b'\'' && i > 0 && matches!(bytes[i - 1], b'e' | b'E');
                i += 1;
                while i < bytes.len() {
                    if escaped && bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == quote {
                        i += 1;
                        if bytes.get(i) != Some(&quote) {
                            break;
                        }
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1;
                while i < bytes.len() && depth > 0 {
                    match (bytes[i], bytes.get(i + 1)) {
                        (b'/', Some(b'*')) => {
                            depth += 1;
                            i += 2;
                        }
                        (b'*', Some(b'/')) => {
                            depth -= 1;
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'$' => {
                let rest = &sql[i + 1..];
                let delimiter_end = rest.find('$').filter(|&end| {
                    let tag = &rest[..end];
                    tag.is_empty()
                        || (tag
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                });
                if let Some(end) = delimiter_end {
                    let after = i + end + 2;
                    let delimiter = &sql[i..after];
                    i = sql[after..]
                        .find(delimiter)
                        .map_or(bytes.len(), |end| after + end + delimiter.len());
                } else {
                    i += 1;
                }
            }
            b'{' => {
                let end = sql[i + 1..].find('}').ok_or("unclosed placeholder")? + i + 1;
                let placeholder = &sql[i + 1..end];
                parts.push(ExpressionPart::Sql(&sql[start..i]));
                parts.push(match placeholder {
                    "me" => ExpressionPart::Me,
                    _ if placeholder.starts_with("date:") => ExpressionPart::Date(
                        Relative::parse(&placeholder[5..])
                            .map_err(|_| "expected {date:<relative>} with a valid relative value")?,
                    ),
                    _ => {
                        let alias = placeholder
                            .strip_prefix("visible:")
                            .filter(|alias| ident(alias, false))
                            .ok_or("expected {me}, {date:<relative>} or {visible:<alias>} with a plain SQL alias")?;
                        ExpressionPart::Visible(alias)
                    }
                });
                i = end + 1;
                start = i;
            }
            b'}' => return Err("closing brace without a placeholder"),
            _ => i += 1,
        }
    }
    parts.push(ExpressionPart::Sql(&sql[start..]));
    Ok(parts)
}

/// Whether `column` is `<alias>.<identifier>`.
fn column_of(alias: &str, column: &str) -> bool {
    column
        .strip_prefix(alias)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|c| ident(c, false))
}

/// A validated field registry. Build one with [`FieldRegistry::builder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRegistry {
    module: &'static str,
    table: &'static str,
    alias: &'static str,
    id_column: &'static str,
    number_column: Option<&'static str>,
    lifecycle: Lifecycle,
    fields: Vec<Field>,
    default_sort: Vec<DefaultSort>,
    text_search: &'static [&'static str],
    linked: bool,
}

impl FieldRegistry {
    /// Starts a registry for `table` (`schema.table`) of `module`, read under `alias`.
    ///
    /// `module` is the module the table belongs to; the visibility predicate uses it to refuse a
    /// scoped token that does not grant the module. It is not checked against the known modules,
    /// so a fixture module works; a scoped token that does not name it sees nothing.
    #[must_use]
    pub fn builder(
        module: &'static str,
        table: &'static str,
        alias: &'static str,
    ) -> FieldRegistryBuilder {
        FieldRegistryBuilder {
            module,
            table,
            alias,
            id_column: None,
            number_column: None,
            lifecycle: Lifecycle::default(),
            fields: Vec::new(),
            default_sort: Vec::new(),
            text_search: &[],
            linked: false,
        }
    }

    /// The module the table belongs to.
    #[must_use]
    pub const fn module(&self) -> &'static str {
        self.module
    }

    /// The table, `schema.table`.
    #[must_use]
    pub const fn table(&self) -> &'static str {
        self.table
    }

    /// The alias the expressions are written with.
    #[must_use]
    pub const fn alias(&self) -> &'static str {
        self.alias
    }

    /// The uuid id column (`w.id`).
    #[must_use]
    pub const fn id_column(&self) -> &'static str {
        self.id_column
    }

    /// The human-key number column (`w.number`), when the table has one.
    #[must_use]
    pub const fn number_column(&self) -> Option<&'static str> {
        self.number_column
    }

    /// The lifecycle columns.
    #[must_use]
    pub const fn lifecycle(&self) -> Lifecycle {
        self.lifecycle
    }

    /// All fields, in declaration order.
    #[must_use]
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The field called `name`.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// The names of all fields, in declaration order (the `linked` name is not listed).
    #[must_use]
    pub fn field_names(&self) -> Vec<&'static str> {
        self.fields.iter().map(|f| f.name).collect()
    }

    /// The sort used when a query gives none.
    #[must_use]
    pub fn default_sort(&self) -> &[DefaultSort] {
        &self.default_sort
    }

    /// The SQL expressions the free-text search looks in (empty: text search is off).
    #[must_use]
    pub const fn text_search(&self) -> &'static [&'static str] {
        self.text_search
    }

    /// Whether `linked has …` conditions are allowed.
    #[must_use]
    pub const fn allows_linked(&self) -> bool {
        self.linked
    }

    /// Whether `expression` is the archive column, i.e. the field reads `archived_at`.
    #[must_use]
    pub fn is_archive_field(&self, field: &Field) -> bool {
        self.lifecycle.archived_at == Some(field.sql)
    }
}

/// Builds a [`FieldRegistry`]; every rule is checked in [`FieldRegistryBuilder::build`].
#[derive(Debug, Clone)]
pub struct FieldRegistryBuilder {
    module: &'static str,
    table: &'static str,
    alias: &'static str,
    id_column: Option<&'static str>,
    number_column: Option<&'static str>,
    lifecycle: Lifecycle,
    fields: Vec<Field>,
    default_sort: Vec<DefaultSort>,
    text_search: &'static [&'static str],
    linked: bool,
}

impl FieldRegistryBuilder {
    /// Sets the uuid id column (`w.id`); required.
    #[must_use]
    pub const fn id_column(mut self, column: &'static str) -> Self {
        self.id_column = Some(column);
        self
    }

    /// Sets the human-key number column (`w.number`).
    #[must_use]
    pub const fn number_column(mut self, column: &'static str) -> Self {
        self.number_column = Some(column);
        self
    }

    /// Sets the lifecycle columns.
    #[must_use]
    pub const fn lifecycle(mut self, lifecycle: Lifecycle) -> Self {
        self.lifecycle = lifecycle;
        self
    }

    /// Adds a field.
    #[must_use]
    pub fn field(mut self, field: Field) -> Self {
        self.fields.push(field);
        self
    }

    /// Adds a key to the default sort.
    #[must_use]
    pub fn default_sort(mut self, field: &'static str, dir: SortDir) -> Self {
        self.default_sort.push(DefaultSort { field, dir });
        self
    }

    /// Turns free-text search on, over these SQL expressions. An entry containing `{ilike}` is a
    /// whole predicate (for example an `EXISTS` probe) with the comparison placed there; any other
    /// entry is an expression that gets `ILIKE <pattern>` appended.
    #[must_use]
    pub const fn text_search(mut self, expressions: &'static [&'static str]) -> Self {
        self.text_search = expressions;
        self
    }

    /// Allows `linked has …` conditions.
    #[must_use]
    pub const fn linked(mut self) -> Self {
        self.linked = true;
        self
    }

    /// Checks every rule and builds the registry.
    ///
    /// # Errors
    /// A [`RegistryError`] naming the first rule that is broken.
    pub fn build(self) -> Result<FieldRegistry, RegistryError> {
        let table_ok = self
            .table
            .split_once('.')
            .is_some_and(|(s, t)| ident(s, false) && ident(t, false));
        if !table_ok {
            return Err(RegistryError::InvalidTable(self.table.to_owned()));
        }
        if !ident(self.alias, false) {
            return Err(RegistryError::InvalidAlias(self.alias.to_owned()));
        }
        let id_column = self
            .id_column
            .filter(|c| column_of(self.alias, c))
            .ok_or_else(|| RegistryError::InvalidColumn(self.id_column.unwrap_or("").to_owned()))?;
        if let Some(c) = self.number_column.filter(|c| !column_of(self.alias, c)) {
            return Err(RegistryError::InvalidColumn(c.to_owned()));
        }
        for c in [self.lifecycle.archived_at, self.lifecycle.deleted_at]
            .into_iter()
            .flatten()
        {
            if !column_of(self.alias, c) {
                return Err(RegistryError::InvalidColumn(c.to_owned()));
            }
        }
        for (i, f) in self.fields.iter().enumerate() {
            check_field(f)?;
            check_jsonb_key(f, self.alias)?;
            if self.fields[..i].iter().any(|p| p.name == f.name) {
                return Err(RegistryError::DuplicateField(f.name.to_owned()));
            }
        }
        for d in &self.default_sort {
            let f = self
                .fields
                .iter()
                .find(|f| f.name == d.field)
                .ok_or_else(|| RegistryError::UnknownDefaultSort(d.field.to_owned()))?;
            if !f.ty.can_sort() {
                return Err(RegistryError::NotSortable(d.field.to_owned()));
            }
        }
        // A default sort on a field not marked sortable is a mistake in the registry too.
        for d in &self.default_sort {
            if !self.fields.iter().any(|f| f.name == d.field && f.sortable) {
                return Err(RegistryError::NotSortable(d.field.to_owned()));
            }
        }
        Ok(FieldRegistry {
            module: self.module,
            table: self.table,
            alias: self.alias,
            id_column,
            number_column: self.number_column,
            lifecycle: self.lifecycle,
            fields: self.fields,
            default_sort: self.default_sort,
            text_search: self.text_search,
            linked: self.linked,
        })
    }
}

fn check_field(f: &Field) -> Result<(), RegistryError> {
    if !field_name(f.name) {
        return Err(RegistryError::InvalidName(f.name.to_owned()));
    }
    if f.name == LINKED {
        return Err(RegistryError::ReservedName(f.name.to_owned()));
    }
    if f.sql.trim().is_empty() {
        return Err(RegistryError::EmptyExpression(f.name.to_owned()));
    }
    let parts = expression_parts(f.sql).map_err(|reason| RegistryError::InvalidPlaceholder {
        field: f.name.to_owned(),
        reason,
    })?;
    if (f.sortable || f.groupable)
        && parts
            .iter()
            .any(|part| !matches!(part, ExpressionPart::Sql(_)))
    {
        return Err(RegistryError::ScopedOrdering(f.name.to_owned()));
    }
    if f.sortable && !f.ty.can_sort() {
        return Err(RegistryError::NotSortable(f.name.to_owned()));
    }
    if let Some(t) = f.contains_sql {
        let parts = [t.prefix, t.suffix, t.value, t.lowered];
        if f.ty != FieldType::TextArray
            || parts
                .iter()
                .any(|p| p.trim().is_empty() || p.contains(['{', '}']))
        {
            return Err(RegistryError::InvalidContainsSql(f.name.to_owned()));
        }
    }
    if let Some(source) = f.group_source {
        let sql = source.sql.trim();
        if !sql.starts_with('(') || !sql.ends_with(')') || sql[1..sql.len() - 1].trim().is_empty() {
            return Err(RegistryError::InvalidGroupSource(f.name.to_owned()));
        }
        expression_parts(sql).map_err(|reason| RegistryError::InvalidPlaceholder {
            field: f.name.to_owned(),
            reason,
        })?;
        if !source.key.can_group() && source.key != FieldType::Text {
            return Err(RegistryError::NotGroupable(f.name.to_owned()));
        }
        check_type(f, source.key)?;
    } else if f.groupable && !f.ty.can_group() {
        return Err(RegistryError::NotGroupable(f.name.to_owned()));
    }
    check_type(f, f.ty)
}

/// Text extraction and containment agree only for string and boolean values, so the hint is
/// limited to those types, and an enum value must not read like a number, a boolean or null.
fn check_jsonb_key(f: &Field, alias: &str) -> Result<(), RegistryError> {
    let Some(hint) = f.jsonb_key else {
        return Ok(());
    };
    let type_ok = match f.ty {
        FieldType::Enum(values) => values
            .iter()
            .all(|v| !matches!(*v, "true" | "false" | "null") && v.parse::<f64>().is_err()),
        FieldType::Text | FieldType::TextArray | FieldType::Bool => true,
        _ => false,
    };
    if !type_ok || !column_of(alias, hint.column) || !ident(hint.key, false) {
        return Err(RegistryError::InvalidJsonbKey(f.name.to_owned()));
    }
    Ok(())
}

fn check_type(f: &Field, ty: FieldType) -> Result<(), RegistryError> {
    match ty {
        FieldType::Enum(values) => {
            if values.is_empty() {
                return Err(invalid_type(f, "an enum needs at least one value"));
            }
            if values
                .iter()
                .enumerate()
                .any(|(i, v)| v.is_empty() || values[..i].contains(v))
            {
                return Err(invalid_type(
                    f,
                    "enum values must be non-empty and distinct",
                ));
            }
        }
        FieldType::Ref { prefixes }
            if prefixes.is_empty() || prefixes.iter().any(|p| Prefix::try_new(p).is_err()) =>
        {
            return Err(invalid_type(
                f,
                "a ref needs one or more prefixes of 1 to 4 capital letters",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn invalid_type(f: &Field, reason: &'static str) -> RegistryError {
    RegistryError::InvalidType {
        field: f.name.to_owned(),
        reason,
    }
}
