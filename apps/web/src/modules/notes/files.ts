import { unwrap } from '@wrapt/api-client/query';
import { moduleRequest } from '@/shell/sdk';

/*
 * Attachments of a page (NTS-FR-13, ADR-0014 "As built"; WK2b D10): register the upload, PUT the
 * bytes once to the store, complete. The files endpoints are in the generated document.
 */

/** The client refuses larger files; the server enforces its own limit too. Single PUTs reach 100 MiB. */
export const MAX_UPLOAD_BYTES = 100 * 1024 * 1024;

const IMAGE_TYPES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/avif',
]);

export interface UploadedNoteFile {
  /** `harness-file:<uuid>`, the form the document stores. */
  url: string;
  name: string;
}

interface Ticket {
  upload_id: string;
  mode: 'single' | 'multipart';
  parts: { n: number; url: string }[];
}

/** `/api/v1/files/{id}/content`: a `302` to a short-lived URL; images load only through it. */
export const noteFileUrl = (id: string): string => `/api/v1/files/${id}/content`;

/**
 * Uploads `file` for the page `noteKey` and returns the `harness-file:` URL for the editor.
 * Errors keep the server's detail (`403` for viewers and read-only pages).
 */
export async function uploadNoteFile(noteKey: string, file: File): Promise<UploadedNoteFile> {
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
        purpose: IMAGE_TYPES.has(contentType) ? 'image' : 'attachment',
        owner_ref: noteKey,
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
  return { url: `harness-file:${meta.id ?? ticket.upload_id}`, name: meta.filename ?? file.name };
}
