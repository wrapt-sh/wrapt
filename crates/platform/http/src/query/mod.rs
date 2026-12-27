//! Collection queries (ADR-0004 D14): the field registry, validation, the text DSL and relative
//! dates, the SQL compiler with keyset cursors, grouping and totals, and [`run`], which does it
//! all against a transaction.

mod compile;
pub mod cursor;
pub mod dsl;
mod exec;
mod group;
mod registry;
pub mod relative;
mod validate;

pub use compile::{
    ID_COLUMN, KEY_COLUMN_PREFIX, QueryEnv, ResolvedRefs, compile_list, compile_total,
};
pub use exec::{
    QueryResult, RunInputs, RunOptions, RunProject, build_groups, build_page, run, run_in_project,
    run_with,
};
pub use group::{COUNT_COLUMN, GROUP_COLUMN, compile_groups};

pub use registry::{
    ContainsSql, DefaultSort, Field, FieldRegistry, FieldRegistryBuilder, FieldType, GroupSource,
    JsonbKey, LINKED, Lifecycle, RegistryError,
};
pub use validate::{
    MAX_SORT_KEYS, Operand, Target, Typed, ValidCondition, ValidFilter, ValidGroupBy, ValidSort,
    ValidatedQuery,
};
