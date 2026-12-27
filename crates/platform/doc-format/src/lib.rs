//! `wrapt-doc-format`: the server half of ADR-0033's document format (D5 and D12).
//!
//! This crate is pure (no IO). Group A of WK2a provides the ProseMirror JSON model, the
//! `harness-doc` v1 schema and its validation, `canonicalize`, the deterministic Markdown
//! serializer with its source map, and the projections. Group G adds the agent operation engine of
//! ADR-0034 ([`ops`]: [`apply_ops`]) and the revert of an agent edit ([`revert`]).

pub mod canonicalize;
mod escape;
mod grammar;
pub mod model;
pub mod ops;
mod parse;
pub mod project;
pub mod refs;
pub mod revert;
pub mod schema;
pub mod serialize;
pub mod validate;
pub mod yjs;

pub use canonicalize::canonicalize;
pub use model::{Mark, Node, YId};
pub use ops::{
    Base, BlockRecord, Op, OpProblem, OpProblemCode, OpsContext, OpsOutcome, RecordKind, Summary,
    apply_ops,
};
pub use parse::{parse, resolve_placeholders};
pub use project::{
    BlockInfo, BlockKey, OutlineEntry, Part, Projection, Refs, ensure_ids, new_block_id, project,
};
pub use revert::{RevertConflict, RevertError, RevertMode, RevertOutcome, revert};
pub use serialize::{BlockMap, Rendered, Seg, SegKind, SerializeOptions, TextMap, serialize};
pub use validate::{ValidationError, validate};
