import { unwrap } from '@wrapt/api-client/query';
import { moduleRequest } from '@/shell/sdk';
import type { UploadOutcome } from './use-attachments';

/*
 * A new thread with files (TC6): the thread is created holding its first message, the files upload
 * against the new key, then the message is released with their ids.
 */

export interface CreatedThread {
  key: string;
  [field: string]: unknown;
}

export interface StartWithFilesResult<T extends CreatedThread = CreatedThread> {
  thread: T;
  /** Files that did not upload; the thread is created but its first message is still held. */
  failures: UploadOutcome['failures'];
  /** The ready files' ids, for a later `releaseFirstInput`. */
  fileIds: string[];
  released: boolean;
  /** Why the release failed after the uploads: the thread exists and still holds its message. */
  releaseError?: unknown;
}

/** `POST /api/v1/threads/{key}/first-input`: a `409` means it was already released. */
export async function releaseFirstInput(key: string, fileIds: readonly string[]): Promise<void> {
  const result = await moduleRequest('POST', '/api/v1/threads/{key}/first-input', {
    pathParams: { key },
    body: { attachments: fileIds },
  });
  if (result.response.status === 409) return;
  unwrap(result);
}

/**
 * Creates the thread with `hold_first_input`, uploads the held files against its key, and releases
 * the first message with their ids. When an upload failed it does not release: the caller shows the
 * failures and, once they are fixed or removed, uploads what is still pending and calls
 * `releaseFirstInput(key, fileIds)`. A failed release does the same: it returns the held thread
 * with the `releaseError`, so a retry releases it instead of creating another.
 */
export async function createThreadWithFiles<T extends CreatedThread = CreatedThread>(options: {
  /** The create body (agent, repos, ...) with the first `message`. */
  body: Record<string, unknown> & { message: string };
  attachments: { uploadAll: (threadKey: string) => Promise<UploadOutcome> };
  /** The create's `Idempotency-Key` (ADR-0004); a retried send replays the same thread. */
  idempotencyKey?: string;
  /**
   * The thread exists and holds its first message: called before the uploads, so a caller whose
   * upload or release then fails retries with `releaseFirstInput` instead of creating again.
   */
  onCreated?: (thread: T) => void;
}): Promise<StartWithFilesResult<T>> {
  const thread = unwrap(
    await moduleRequest<T>('POST', '/api/v1/threads', {
      body: { ...options.body, hold_first_input: true },
      ...(options.idempotencyKey === undefined ? {} : { idempotencyKey: options.idempotencyKey }),
    }),
  );
  options.onCreated?.(thread);
  const { fileIds, failures } = await options.attachments.uploadAll(thread.key);
  if (failures.length > 0) return { thread, failures, fileIds, released: false };
  try {
    await releaseFirstInput(thread.key, fileIds);
  } catch (releaseError) {
    return { thread, failures: [], fileIds, released: false, releaseError };
  }
  return { thread, failures: [], fileIds, released: true };
}
