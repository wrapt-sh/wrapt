//! The advisory lock that orders C15 erasure against merges and plugin purges.

/// The transaction-level advisory lock that orders C15 erasure against merges and plugin purges
/// (DR5c part 1). It is the key the CRM has always used, so binaries of the previous
/// release take the same lock during a rolling restart.
///
/// - **Exclusive:** the CRM's erasure, the CRM's trash and person-trash purges, the CRM purge's
///   final transaction, and the Directory's own C15 erasure. No other holder runs beside it.
/// - **Shared, from the transaction's first statement:** CRM person and company merges, every CRM
///   purge transaction that changes rows, and every [`DirectoryWrites::purge_source`]
///   transaction. Shared holders run together and wait for an exclusive one.
///
/// Every holder takes it as the first statement of its transaction, before it holds a row lock, so
/// waiting for it adds no deadlock. Advisory locks need no grant, so a caller's transaction takes
/// it whatever its role.
///
/// [`DirectoryWrites::purge_source`]: crate::DirectoryWrites::purge_source
pub const MERGE_ERASURE_LOCK: i64 = 0x4352_4d5f_4d45_5247;
