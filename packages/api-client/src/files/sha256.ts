import { UploadError } from './errors.ts';

/** SV2 accepts a declared digest for single uploads only. */
export async function sha256(file: Blob, signal?: AbortSignal): Promise<string> {
  const check = () => {
    if (signal?.aborted) throw new UploadError('aborted');
  };
  check();
  const bytes = await file.arrayBuffer();
  check();
  const digest = await crypto.subtle.digest('SHA-256', bytes);
  check();
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}
