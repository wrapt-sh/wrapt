import { ApiError } from '../query/errors.ts';

export type UploadErrorKind =
  'too_large' | 'forbidden' | 'quarantined' | 'expired' | 'aborted' | 'network' | 'server';

interface UploadErrorOptions {
  message?: string | undefined;
  status?: number | undefined;
  uploadId?: string | undefined;
  cause?: unknown;
}

const messages: Record<UploadErrorKind, string> = {
  too_large: 'The file exceeds the upload limit.',
  forbidden: 'You cannot upload files to this entity.',
  quarantined: 'The file failed upload validation.',
  expired: 'The upload expired. Upload again.',
  aborted: 'Upload canceled.',
  network: 'The upload connection failed. Try again.',
  server: 'The upload could not be completed. Try again.',
};

export class UploadError extends Error {
  readonly kind: UploadErrorKind;
  readonly status: number;
  /** Keep this id and the original file to resume a failed upload. */
  readonly uploadId: string | undefined;

  constructor(kind: UploadErrorKind, options: UploadErrorOptions = {}) {
    super(
      kind === 'expired' ? messages.expired : (options.message ?? messages[kind]),
      options.cause === undefined ? undefined : { cause: options.cause },
    );
    this.name = 'UploadError';
    this.kind = kind;
    this.status = options.status ?? 0;
    this.uploadId = options.uploadId;
  }
}

/** Classify SDK failures without creating another API transport. */
export function toUploadError(error: unknown, uploadId?: string): UploadError {
  if (error instanceof UploadError) {
    if (uploadId === undefined || error.uploadId !== undefined) return error;
    return new UploadError(error.kind, {
      status: error.status,
      message: error.message,
      uploadId,
      cause: error,
    });
  }
  const status = error instanceof ApiError ? error.status : 0;
  let kind: UploadErrorKind = 'server';
  if (error instanceof Error && error.name === 'AbortError') kind = 'aborted';
  else if (error instanceof TypeError || (error instanceof ApiError && error.kind === 'network'))
    kind = 'network';
  else if (
    status === 413 ||
    (error instanceof ApiError &&
      (error.code === 'too_large' || error.problem?.errors?.some((e) => e.code === 'too_large')))
  )
    kind = 'too_large';
  else if (status === 403 || status === 401) kind = 'forbidden';
  else if (status === 422) kind = 'quarantined';
  else if (status === 404 || status === 410) kind = 'expired';
  return new UploadError(kind, {
    status,
    uploadId,
    message: error instanceof Error ? error.message : undefined,
    cause: error,
  });
}
