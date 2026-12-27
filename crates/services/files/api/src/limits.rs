//! Size and lifetime constants of ADR-0014 ("Upload API", "Limits").

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Largest size uploaded with a single PUT: 100 MiB.
pub const SINGLE_UPLOAD_LIMIT_BYTES: u64 = 100 * MIB;
/// Part size of a multipart upload: 16 MiB.
pub const PART_SIZE_BYTES: u64 = 16 * MIB;
/// Part size of a multipart upload above [`LARGE_UPLOAD_THRESHOLD_BYTES`]: 64 MiB.
pub const LARGE_PART_SIZE_BYTES: u64 = 64 * MIB;
/// Above this size the part size is [`LARGE_PART_SIZE_BYTES`]: 10 GiB.
pub const LARGE_UPLOAD_THRESHOLD_BYTES: u64 = 10 * GIB;
/// The attachment size limit: 5 GiB (the service's ceiling; owners may set lower limits).
pub const ATTACHMENT_LIMIT_BYTES: u64 = 5 * GIB;
/// S3's smallest part (except the last): 5 MiB.
pub const MIN_PART_SIZE_BYTES: u64 = 5 * MIB;
/// S3's largest number of parts.
pub const MAX_PARTS: u32 = 10_000;
/// Lifetime of a download URL in seconds (ADR-0014: 5 minutes).
pub const DOWNLOAD_TTL_S: u64 = 300;
/// Lifetime of an upload URL in seconds (1 hour, capped at the upload's expiry).
pub const UPLOAD_URL_TTL_S: u64 = 3600;
/// Default lifetime of a pending upload in seconds (24 hours).
pub const UPLOAD_TTL_S: u64 = 86_400;
