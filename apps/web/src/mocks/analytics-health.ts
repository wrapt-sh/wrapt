import type { IngestHealth } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, problem, roleOf } from './http';

/*
 * `GET /api/v1/analytics/health` for `pnpm dev:mock` and the tests (DT6b I4): the ingestion
 * health of the fictional namespace `acme`, administrators only, with the server's shape and
 * validation (`namespace` required, `hours` 1 to 168, an unknown namespace is 404).
 */

const NAMESPACE = 'acme';

function health(hours: number): IngestHealth {
  const to = Date.parse('2026-10-29T12:00:00Z');
  const scale = hours / 24;
  const n = (value: number): number => Math.round(value * scale);
  const stored = n(412_800);
  return {
    namespace: NAMESPACE,
    from: new Date(to - hours * 3_600_000).toISOString(),
    to: new Date(to).toISOString(),
    hours,
    events_per_second: stored / (hours * 3600),
    received: n(431_200),
    accepted: n(428_900),
    rejected: [
      { reason: 'missing_event', count: n(1_460) },
      { reason: 'too_large', count: n(840) },
    ],
    dropped: [
      { reason: 'consent_not_granted', count: n(15_900) },
      { reason: 'consent_denied', count: n(2_300) },
    ],
    violations: [
      { reason: 'type_mismatch:plan', count: n(120) },
      { reason: 'missing_required:workspace_id', count: n(34) },
    ],
    violation_rate: 0.0004,
    pii_removals: [
      { reason: 'email', count: n(310) },
      { reason: 'phone', count: n(12) },
    ],
    rate_limited: n(7),
    late_events: n(2_100),
    late_rate: 0.0051,
    duplicate_rate: 0.0003,
    duplicate_day: '2026-10-28',
    sdk_versions: [
      { lib: 'web-sdk', version: '1.4.0', events: n(371_000) },
      { lib: 'web-sdk', version: '1.3.2', events: n(30_400) },
      { lib: 'node', version: '0.9.1', events: n(11_400) },
    ],
  };
}

export const healthHandlers: HttpHandler[] = [
  http.get('/api/v1/analytics/health', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden', 'Forbidden');
    const url = new URL(request.url);
    const namespace = url.searchParams.get('namespace');
    if (!namespace)
      return problem(400, 'invalid_query', 'Invalid query', {
        errors: [
          {
            pointer: '/namespace',
            code: 'invalid_parameter',
            message: '`namespace` is required',
          },
        ],
      });
    const raw = url.searchParams.get('hours');
    const hours = raw === null ? 24 : Number(raw);
    if (!Number.isInteger(hours) || hours < 1 || hours > 168)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/hours', code: 'out_of_range', message: 'hours is 1 to 168' }],
      });
    if (namespace !== NAMESPACE) return problem(404, 'not_found', 'Not found');
    return HttpResponse.json(health(hours));
  }),
];
