import { uploadFile, type UploadProgress } from '@wrapt/api-client/files';
import { moduleRequest } from '@/shell/sdk';

/*
 * One file for a thread (TC6): the shared upload helper (register, one presigned PUT without
 * cookies, complete; ADR-0014 "As implemented (WK1b)") with purpose `attachment` and the thread
 * key as owner.
 */

/** The server's own limit (the threads attachment policy); the client refuses first. */
export const MAX_ATTACHMENT_BYTES = 25 * 1024 * 1024;

export interface UploadedThreadFile {
  fileId: string;
  name: string;
  size: number;
  contentType: string;
}

/** Uploads `file` for the thread `threadKey`; errors keep the server's problem detail. */
export async function uploadThreadFile(
  threadKey: string,
  file: File,
  options: {
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: UploadProgress) => void) | undefined;
  } = {},
): Promise<UploadedThreadFile> {
  if (file.size > MAX_ATTACHMENT_BYTES) {
    throw new Error(`“${file.name}” is over 25 MB. Choose a smaller file.`);
  }
  const meta = await uploadFile({
    file,
    ownerRef: threadKey,
    purpose: 'attachment',
    request: moduleRequest,
    signal: options.signal,
    onProgress: options.onProgress,
  });
  return {
    fileId: meta.id,
    name: file.name,
    size: file.size,
    contentType: file.type === '' ? 'application/octet-stream' : file.type,
  };
}

/** `12 KB`, `3.4 MB`. */
export function formatFileSize(bytes: number): string {
  if (bytes < 1024) return `${String(bytes)} B`;
  const divisor = bytes < 1024 ** 2 ? 1024 : 1024 ** 2;
  const value = new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 }).format(
    bytes / divisor,
  );
  return `${value} ${divisor === 1024 ? 'KB' : 'MB'}`;
}
