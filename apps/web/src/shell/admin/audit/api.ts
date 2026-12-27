import { createApiClient, type Paths } from '@wrapt/api-client/client';
import type { Bootstrap } from '@wrapt/api-client/platform';
import { newIdempotencyKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions } from '@/data/bound-queries';

export type AuditPage =
  Paths['/api/v1/admin/audit']['get']['responses'][200]['content']['application/json'];
export type AuditEntry = AuditPage['items'][number];
export type AuditDetail =
  Paths['/api/v1/admin/audit/{id}']['get']['responses'][200]['content']['application/json'];
export type EventSummary = AuditDetail['causes'][number];
export type EventTypes =
  Paths['/api/v1/admin/events/types']['get']['responses'][200]['content']['application/json'];
export type AuditExportBody =
  Paths['/api/v1/admin/audit:export']['post']['requestBody']['content']['application/json'];
export type AuditFilters = Omit<AuditExportBody, 'format'>;
export type ExportFormat = AuditExportBody['format'];

export function auditListParams(filters: AuditFilters): Record<string, string> {
  return Object.fromEntries(
    Object.entries(filters).flatMap(([key, value]) =>
      value == null || value === '' || (Array.isArray(value) && value.length === 0)
        ? []
        : [[key, Array.isArray(value) ? value.join(',') : value]],
    ),
  );
}

export function auditListQuery(api: PlatformApi, filters: AuditFilters, traversal = 0) {
  const params = auditListParams(filters);
  return {
    ...infiniteListQueryOptions({
      module: 'shell',
      collection: 'admin-audit',
      params: { ...params, traversal },
      initialPageParam: null as string | null,
      fetch: (cursor, signal) =>
        api.request<AuditPage>('GET', '/api/v1/admin/audit', {
          signal,
          query: { ...params, limit: 50, cursor: cursor ?? undefined },
        }),
      getNextPageParam: (page: AuditPage) => page.next_cursor ?? undefined,
    }),
    gcTime: 0,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  };
}

export function auditDetailQuery(api: PlatformApi, id: string) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'admin-audit-entry',
      params: { id },
      fetch: (signal) =>
        api.request<AuditDetail>('GET', '/api/v1/admin/audit/{id}', { signal, pathParams: { id } }),
    }),
    gcTime: 0,
  };
}

export function eventTypesQuery(api: PlatformApi) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'admin-event-types',
      params: {},
      fetch: (signal) => api.request<EventTypes>('GET', '/api/v1/admin/events/types', { signal }),
    }),
    gcTime: 0,
  };
}

/** RFC 6266 attachment names, including UTF-8 filename*. Never invent a server filename. */
export function attachmentFilename(header: string | null): string | undefined {
  const encoded = /(?:^|;)\s*filename\*\s*=\s*UTF-8'[^']*'([^;]+)/i.exec(header ?? '')?.[1];
  if (encoded) {
    try {
      return decodeURIComponent(encoded.trim());
    } catch {
      /* Try the plain filename. */
    }
  }
  const match = /(?:^|;)\s*filename\s*=\s*(?:"((?:[^"\\]|\\.)*)"|([^;]+))/i.exec(header ?? '');
  return match?.[1]?.replace(/\\(.)/g, '$1') ?? match?.[2]?.trim();
}

/**
 * PlatformApi's successful responses are JSON-only. Use its authenticated bootstrap for the
 * current origin and CSRF token, then the same generated client in blob mode for this endpoint.
 */
export async function exportAudit(api: PlatformApi, filters: AuditFilters, format: ExportFormat) {
  const session = await api.request<Bootstrap>('GET', '/api/v1/bootstrap');
  const bootstrap = unwrap(session);
  const origin = new URL(session.response.url || globalThis.location.href).origin;
  const client = createApiClient({
    baseUrl: origin,
    client: `web/${bootstrap.release.version}`,
    csrfToken: () => bootstrap.csrf_token,
  });
  const body: AuditExportBody = { ...filters, format };
  const result = await client.POST('/api/v1/admin/audit:export', {
    body,
    parseAs: 'blob',
    headers: { 'Idempotency-Key': newIdempotencyKey() },
  });
  const blob = unwrap(result);
  const filename = attachmentFilename(result.response.headers.get('Content-Disposition'));
  if (!filename) throw new Error('The export has no filename. Please try again.');
  return { blob, filename };
}

export function auditExportErrorMessage(error: unknown): string {
  const problem = toApiError(error).problem;
  if (problem?.errors?.some((entry) => entry.code === 'too_many_rows'))
    return 'More than 10,000 entries match. Narrow the filters.';
  return "Couldn't export audit entries. Please try again.";
}
