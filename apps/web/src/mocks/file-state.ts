/** Shared file memory, independent of Tasks and the HTTP handlers. */
import type { Paths } from '@wrapt/api-client/client';

type JsonResponse<T> = NonNullable<T> extends { 'application/json': infer R } ? R : never;
export type FileMeta = JsonResponse<
  Paths['/api/v1/files/{id}']['get']['responses'][200]['content']
>;
export type UploadTicket = JsonResponse<
  Paths['/api/v1/files/uploads']['post']['responses'][201]['content']
>;
export type UploadState = JsonResponse<
  Paths['/api/v1/files/uploads/{id}']['get']['responses'][200]['content']
>;
export type Register =
  Paths['/api/v1/files/uploads']['post']['requestBody']['content']['application/json'];
export type Complete = NonNullable<
  Paths['/api/v1/files/uploads/{id}:complete']['post']['requestBody']
>['content']['application/json'];
export type Refresh = NonNullable<
  Paths['/api/v1/files/uploads/{id}:refresh']['post']['requestBody']
>['content']['application/json'];
type Part = UploadState['uploaded_parts'][number] & { bytes: Uint8Array<ArrayBuffer> };
export interface Pending {
  upload_id: string;
  owner_ref: string;
  creator: string;
  mode: UploadTicket['mode'];
  part_size: number;
  part_count: number;
  expires_at: string;
  declared: Register;
  parts: Map<number, Part>;
}
interface Grant {
  upload: string;
  n: number;
  expires: number;
}
export const mockFiles = {
  items: new Map<string, FileMeta>(),
  uploads: new Map<string, Pending>(),
  content: new Map<string, Uint8Array<ArrayBuffer>>(),
};
export const grants = new Map<string, Grant>();
export const downloads = new Map<string, { id: string; expires: number }>();
export const seen = new Map<string, { fingerprint: string; status: number }>();
export function resetMockFiles(): void {
  mockFiles.items.clear();
  mockFiles.uploads.clear();
  mockFiles.content.clear();
  grants.clear();
  downloads.clear();
  seen.clear();
}
