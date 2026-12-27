import { toApiError } from '@wrapt/api-client/query';

/** The Threads-specific outcome of a problem (`reason` extension, AG6a contract), if there is one. */
export function problemReason(error: unknown): string | undefined {
  const problem = toApiError(error).problem as { reason?: unknown } | undefined;
  return typeof problem?.reason === 'string' ? problem.reason : undefined;
}

/** The server's detail line, or `fallback`. */
export function errorDetail(error: unknown, fallback: string): string {
  const api = toApiError(error);
  return api.problem?.detail ?? (api.message === api.kind ? fallback : api.message);
}
