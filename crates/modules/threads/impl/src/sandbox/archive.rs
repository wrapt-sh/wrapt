//! Chunked gzip session files, assembled from individually posted relay parts (G8b).
//!
//! Postgres supplies the base64 codec, so this crate needs no additional dependency. Validate
//! canonical standard padded base64, decoded size and gzip magic before calling `decode`.
//! Content is never decompressed here; its sha256 is the uncompressed file's, checked by
//! threadd on restore. Never log the body, path or session id.

use std::sync::Arc;

// The query below names its type override with the old crate path: that text is the key of the
// checked-in .sqlx cache (ADR-0113 keep-list), so the old crate name is an alias here.
use uuid::Uuid;
use wrapt_core as harness_core;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::internal::{
    InternalErrorCode, SessionArchive, SessionArchivePart, SessionArchivePartAck,
    SessionArchiveQuery,
};
use wrapt_threads_api::{ThreadId, ThreadsError};

use super::{InternalError, fence, locate, system};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// Maximum decoded (compressed) file size.
pub const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum base64 characters in one relay part, below the platform's 1 MiB request limit.
pub const MAX_ARCHIVE_PART_CHARS: usize = 786_432;

fn invalid(detail: &str) -> InternalError {
    InternalError::new(InternalErrorCode::InvalidRequest, detail)
}

fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn validate(body: &SessionArchivePart) -> Result<(), InternalError> {
    if body.path.is_empty()
        || body.path.len() > 512
        || body.path.starts_with('/')
        || body.path.contains('\0')
        || body.path.split('/').any(|part| part == "..")
    {
        return Err(invalid(
            "path must be relative, without parent components, and at most 512 bytes",
        ));
    }
    if body.sha256.len() != 64
        || !body
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid(
            "sha256 must be 64 lowercase hexadecimal characters",
        ));
    }
    if !(1..=64).contains(&body.parts) || body.part >= body.parts {
        return Err(invalid(
            "parts must be 1 through 64 and part must be less than parts",
        ));
    }
    let encoded = body.content_b64.as_bytes();
    if encoded.is_empty() || encoded.len() > MAX_ARCHIVE_PART_CHARS {
        return Err(invalid(
            "content_b64 must contain 1 through 786432 characters",
        ));
    }
    let data_len = encoded
        .iter()
        .position(|b| *b == b'=')
        .unwrap_or(encoded.len());
    if !encoded[..data_len].iter().all(|b| digit(*b).is_some())
        || (data_len != encoded.len()
            && (body.part != body.parts - 1 || !encoded[data_len..].iter().all(|b| *b == b'=')))
    {
        return Err(invalid(
            "content_b64 must use standard base64 with padding only at the end of the last part",
        ));
    }
    Ok(())
}

fn validate_complete(encoded: &[u8]) -> Result<(), InternalError> {
    // Bound decoded allocations before Postgres's base64 decoder runs.
    if encoded.len() > MAX_ARCHIVE_BYTES.div_ceil(3) * 4 {
        return Err(invalid("content_b64 exceeds the 32 MiB decoded limit"));
    }
    if encoded.is_empty() || !encoded.len().is_multiple_of(4) {
        return Err(invalid("content_b64 must be standard padded base64"));
    }
    let padding = if encoded.ends_with(b"==") {
        2
    } else {
        usize::from(encoded.ends_with(b"="))
    };
    let data = &encoded[..encoded.len() - padding];
    if !data.iter().all(|byte| digit(*byte).is_some()) {
        return Err(invalid("content_b64 must be standard padded base64"));
    }
    // RFC 4648 requires zero unused bits: reject alternate encodings of the same bytes.
    let last = data.last().and_then(|b| digit(*b)).unwrap_or(0);
    if (padding == 2 && last & 15 != 0) || (padding == 1 && last & 3 != 0) {
        return Err(invalid("content_b64 must be standard padded base64"));
    }
    let bytes = encoded.len() / 4 * 3 - padding;
    if bytes > MAX_ARCHIVE_BYTES {
        return Err(invalid("content_b64 exceeds the 32 MiB decoded limit"));
    }
    // 0x1f 0x8b => H4 followed by a sextet whose upper four bits are 1011.
    if bytes < 2 || !data.starts_with(b"H4") || digit(data[2]).is_none_or(|b| b >> 2 != 11) {
        return Err(invalid("content_b64 must contain gzip bytes"));
    }
    Ok(())
}

/// Stages one relay part under the sandbox's thread, fenced and serialized with sandbox
/// changes and every other use of the archive id. Assembles only when every part is present.
/// A duplicate sha256 does not prune anything. Only a new complete row replaces older rows of
/// the same session, in this transaction, so concurrent uploads cannot leave two latest rows.
///
/// # Errors
/// `404` for an unknown sandbox, `409` for a stale generation, `422` for invalid input, or
/// `503` when the store is unavailable. Details never quote archive metadata or content.
pub async fn store_session_archive(
    deps: &ThreadsDeps,
    sandbox: &str,
    body: &SessionArchivePart,
) -> Result<SessionArchivePartAck, InternalError> {
    validate(body)?;
    let part = i32::try_from(body.part).map_err(|_| invalid("invalid part index"))?;
    let parts = i32::try_from(body.parts).map_err(|_| invalid("invalid part count"))?;
    let cx = system(deps);
    let now = cx.now();
    let id = Uuid::now_v7();
    let sandbox = sandbox.to_owned();
    let upload = Arc::new(body.clone());
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.clone();
        let body = upload.clone();
        Box::pin(async move {
            let (thread, sb) = locate(tx, &sandbox, true).await?;
            fence(&sb, body.generation)?;
            // The id is global, including attempts to reuse it from a different thread.
            sqlx::query(
                "SELECT pg_advisory_xact_lock(hashtextextended('threads.session_archive:' || $1::text, 0))",
            )
            .bind(body.archive_id.to_string())
            .execute(&mut **tx)
            .await?;
            let mismatched = sqlx::query_scalar!(
                "SELECT EXISTS (
                    SELECT 1 FROM threads.session_archive_part WHERE archive_id = $1
                    AND (thread_id <> $2 OR agent <> $3 OR session_id <> $4 OR path <> $5
                         OR sha256 <> $6 OR parts <> $7)
                 ) AS \"mismatched!\"",
                body.archive_id,
                thread.id,
                body.agent.as_str(),
                &body.session_id,
                &body.path,
                &body.sha256,
                parts,
            )
            .fetch_one(&mut **tx)
            .await?;
            if mismatched {
                return Ok::<_, Failure>(Err(invalid("archive metadata must match every part")));
            }
            sqlx::query!(
                "INSERT INTO threads.session_archive_part
                 (thread_id, archive_id, part, parts, agent, session_id, path, sha256, content, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 ON CONFLICT (archive_id, part) DO UPDATE SET content = EXCLUDED.content
                 WHERE threads.session_archive_part.content IS DISTINCT FROM EXCLUDED.content",
                thread.id,
                body.archive_id,
                part,
                parts,
                body.agent.as_str(),
                &body.session_id,
                &body.path,
                &body.sha256,
                &body.content_b64,
                now,
            )
            .execute(&mut **tx)
            .await?;
            sqlx::query!(
                "DELETE FROM threads.session_archive_part WHERE thread_id = $1
                 AND ((session_id = $2 AND archive_id <> $3)
                      OR created_at < $4::timestamptz - interval '24 hours')",
                thread.id,
                &body.session_id,
                body.archive_id,
                now,
            )
            .execute(&mut **tx)
            .await?;
            let count = sqlx::query_scalar!(
                "SELECT count(*) AS \"count!\" FROM threads.session_archive_part WHERE archive_id = $1",
                body.archive_id,
            )
            .fetch_one(&mut **tx)
            .await?;
            // The primary key and the checked index range imply exactly 0..parts here.
            if count != i64::from(parts) {
                return Ok(Ok(SessionArchivePartAck {
                    complete: false,
                    stored: false,
                    sha256: body.sha256.clone(),
                }));
            }
            let content = sqlx::query_scalar!(
                "SELECT string_agg(content, '' ORDER BY part) AS \"content!\"
                 FROM threads.session_archive_part WHERE archive_id = $1",
                body.archive_id,
            )
            .fetch_one(&mut **tx)
            .await?;
            if let Err(error) = validate_complete(content.as_bytes()) {
                delete_parts(tx, body.archive_id).await?;
                // Return the validation error as a value so retry_tx commits the cleanup.
                return Ok(Err(error));
            }
            // F2-1: the sha256 becomes that of the redacted content, which a restore verifies.
            let (content, sha256) = match super::redact::archive(&sandbox, &content) {
                Ok(Some(redacted)) => (redacted.content_b64, redacted.sha256),
                Ok(None) => (content, body.sha256.clone()),
                Err(()) => {
                    delete_parts(tx, body.archive_id).await?;
                    return Ok(Err(invalid("the session archive could not be inspected")));
                }
            };
            let result = sqlx::query!(
                "INSERT INTO threads.session_archive
                 (id, thread_id, agent, session_id, path, sha256, content, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, decode($7, 'base64'), $8)
                 ON CONFLICT (thread_id, sha256) DO NOTHING",
                id,
                thread.id,
                body.agent.as_str(),
                &body.session_id,
                &body.path,
                &sha256,
                &content,
                now,
            )
            .execute(&mut **tx)
            .await?;
            let stored = result.rows_affected() == 1;
            if stored {
                sqlx::query!(
                    "DELETE FROM threads.session_archive
                     WHERE thread_id = $1 AND session_id = $2 AND id <> $3",
                    thread.id,
                    &body.session_id,
                    id,
                )
                .execute(&mut **tx)
                .await?;
            }
            delete_parts(tx, body.archive_id).await?;
            Ok(Ok(SessionArchivePartAck {
                complete: true,
                stored,
                sha256: body.sha256.clone(),
            }))
        })
    })
    .await
    .map_err(ThreadsError::from)?
}

async fn delete_parts(tx: &mut Tx, archive: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM threads.session_archive_part WHERE archive_id = $1",
        archive
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Reads the latest archive for a session within the sandbox's thread, preserving its path.
///
/// # Errors
/// `404` when the sandbox or session is unknown, or `503` when the store is unavailable.
pub async fn session_archive(
    deps: &ThreadsDeps,
    sandbox: &str,
    query: &SessionArchiveQuery,
) -> Result<SessionArchive, InternalError> {
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    let query = query.clone();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.clone();
        let query = query.clone();
        Box::pin(async move {
            let (thread, _) = locate(tx, &sandbox, false).await?;
            let row = sqlx::query!(
                "SELECT agent, session_id, path, sha256,
                        replace(encode(content, 'base64'), E'\\n', '') AS \"content_b64!\",
                        created_at AS \"created_at!: harness_core::Timestamp\"
                 FROM threads.session_archive WHERE thread_id = $1 AND session_id = $2
                 ORDER BY created_at DESC, id DESC LIMIT 1",
                thread.id,
                &query.session_id,
            )
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
            Ok::<_, Failure>(SessionArchive {
                agent: row.agent.parse().map_err(unavailable)?,
                session_id: row.session_id,
                path: row.path,
                sha256: row.sha256,
                content_b64: row.content_b64,
                created_at: row.created_at,
            })
        })
    })
    .await
    .map_err(ThreadsError::from)
    .map_err(InternalError::from)
}

/// Deletes a thread's session files and staged parts in its transcript purge (ADR-0019).
/// The caller owns the purge decision and transaction; rolling it back also restores these
/// rows. This is deliberately independent of the 30-day workspace/snapshot tiering policy.
/// Returns the number of complete archive rows deleted.
///
/// # Errors
/// The database error if the archive deletion fails; the caller must roll back the purge.
pub async fn purge_session_archives(tx: &mut Tx, thread: ThreadId) -> Result<u64, sqlx::Error> {
    let thread = thread.as_uuid();
    sqlx::query!(
        "DELETE FROM threads.session_archive_part WHERE thread_id = $1",
        thread
    )
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query!(
        "DELETE FROM threads.session_archive WHERE thread_id = $1",
        thread
    )
    .execute(&mut **tx)
    .await?
    .rows_affected())
}
