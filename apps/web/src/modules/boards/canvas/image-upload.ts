import { unwrap } from '@wrapt/api-client/query';
import { moduleRequest } from '@/shell/sdk';
import type { UploadedBoardFile, UploadPurpose } from './board-ui';

/*
 * An image or a file for a board goes through the files service as Notes' attachments do (ADR-0014): register
 * the upload, PUT the bytes once to the store, complete. The item stores the file's id in `d.file`;
 * the browser loads it through `/api/v1/files/{id}/content`.
 */

/** The client refuses larger files; the server enforces its own limit too. Single PUTs reach 100 MiB. */
export const MAX_UPLOAD_BYTES = 100 * 1024 * 1024;

interface Ticket {
  upload_id: string;
  mode: 'single' | 'multipart';
  parts: { n: number; url: string }[];
}

/**
 * Uploads `file` for the board `boardKey` and returns the file's id and name. `purpose` says what
 * the file is for: `image` (a picture on the canvas, the default) or `attachment` (a file card).
 * Errors keep the server's detail (`403` for read-only people).
 */
export async function uploadBoardFile(
  boardKey: string,
  file: File,
  purpose: UploadPurpose = 'image',
): Promise<UploadedBoardFile> {
  if (file.size > MAX_UPLOAD_BYTES) {
    throw new Error(`"${file.name}" is over 100 MB. Choose a smaller file.`);
  }
  const contentType = file.type === '' ? 'application/octet-stream' : file.type;
  const ticket = unwrap(
    await moduleRequest<Ticket>('POST', '/api/v1/files/uploads', {
      body: {
        filename: file.name,
        content_type: contentType,
        size: file.size,
        purpose,
        owner_ref: boardKey,
      },
    }),
  );
  if (ticket.mode !== 'single') {
    throw new Error('This file needs a multipart upload, which is not supported here.');
  }
  const target = ticket.parts[0]?.url;
  if (target === undefined) throw new Error('The upload has no destination.');
  // The store is another origin with its own signed URL: no cookies, the declared type.
  const put = await fetch(target, {
    method: 'PUT',
    body: file,
    headers: { 'Content-Type': contentType },
    credentials: 'omit',
  });
  if (!put.ok) throw new Error(`The upload failed (${String(put.status)}). Try again.`);
  const complete = () =>
    moduleRequest<{ id?: string; filename?: string }>(
      'POST',
      '/api/v1/files/uploads/{id}:complete',
      { pathParams: { id: ticket.upload_id }, body: {} },
    );
  let result = await complete();
  // 409: superseded, retry once.
  if (result.response.status === 409) result = await complete();
  const meta = unwrap(result);
  return { id: meta.id ?? ticket.upload_id, name: meta.filename ?? file.name };
}
