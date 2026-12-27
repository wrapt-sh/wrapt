import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, authenticateUnsafe, jsonBody, object, problem } from './http';
import { mockState } from './state';

type Config =
  Paths['/api/v1/me/push-config']['get']['responses'][200]['content']['application/json'];

/**
 * The mock of OS3f's push endpoints: the public key and the title setting, and this person's
 * browser registrations (an upsert by endpoint, a key bound to the registration, `:remove` that
 * answers 204 for any endpoint). Subscribing sets `enabled`, as the server does.
 */
const noStore = { 'Cache-Control': 'no-store' };

function config(): Config {
  const push = mockState.push;
  return {
    vapid_public_key: push.vapidPublicKey,
    enabled: push.enabledOnce,
    title: push.title,
  };
}

export const pushHandlers: HttpHandler[] = [
  http.get('/api/v1/me/push-config', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(config(), { headers: noStore });
  }),

  http.patch('/api/v1/me/push-config', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const title = body.title;
    if (title !== undefined && title !== null && title !== 'generic' && title !== 'item') {
      return problem(422, 'validation_failed', 'Invalid push title', {
        errors: [{ pointer: '/title', code: 'enum' }],
      });
    }
    if (title === 'generic' || title === 'item') mockState.push.title = title;
    if (title === null) mockState.push.title = 'generic';
    return HttpResponse.json(config(), { headers: noStore });
  }),

  http.post('/api/v1/me/push-subscriptions', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const { endpoint, p256dh, auth: secret, vapid_public_key: key } = body;
    if (
      typeof endpoint !== 'string' ||
      !endpoint.startsWith('https://') ||
      typeof p256dh !== 'string' ||
      typeof secret !== 'string' ||
      typeof key !== 'string'
    ) {
      return problem(422, 'validation_failed', 'Invalid push subscription');
    }
    const push = mockState.push;
    if (push.failNextWithKeyChanged || key !== push.vapidPublicKey) {
      push.failNextWithKeyChanged = false;
      return problem(409, 'push.key_changed', 'The push key changed');
    }
    const existing = push.subscriptions.find((s) => s.endpoint === endpoint);
    if (existing) {
      existing.vapidPublicKey = key;
      return HttpResponse.json({ id: existing.id }, { status: 200, headers: noStore });
    }
    const id = `0192f3a0-0000-7000-8000-${String(push.subscriptions.length + 1).padStart(12, '0')}`;
    push.subscriptions.push({ id, endpoint, vapidPublicKey: key });
    push.enabledOnce = true;
    return HttpResponse.json({ id }, { status: 201, headers: noStore });
  }),

  http.post('/api/v1/me/push-subscriptions\\:remove', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body: unknown = await request.json().catch(() => null);
    if (!object(body) || typeof body.endpoint !== 'string') {
      return problem(422, 'validation_failed', 'Invalid push subscription');
    }
    mockState.push.subscriptions = mockState.push.subscriptions.filter(
      (s) => s.endpoint !== body.endpoint,
    );
    return new HttpResponse(null, { status: 204 });
  }),
];
