import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import {
  acceptHandover,
  acceptPooled,
  addContext,
  addMember,
  continueOnRunner,
  createBucket,
  createThread,
  declineHandover,
  fetchBlob,
  fetchEvents,
  finishThread,
  interruptThread,
  patchThread,
  presence,
  removeContext,
  removeMember,
  requestHandover,
  resolveApproval,
  resumeThread,
  retryThread,
  sendMessage,
  setBucketCredential,
  stopThread,
  suspendThread,
  switchDriver,
  updateBucket,
  bucketAction,
} from './requests';

interface Seen {
  method: string;
  path: string;
  search: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const url = new URL(request.url);
    seen.push({
      method: request.method,
      path: url.pathname,
      search: url.search,
      headers: request.headers,
      body: text === '' ? undefined : (JSON.parse(text) as unknown),
    });
    if (url.pathname.endsWith('/blobs/blob-1'))
      return new HttpResponse('line 1\nline 2', { headers: { 'Content-Type': 'text/plain' } });
    if (
      request.method === 'DELETE' ||
      url.pathname.endsWith(':presence') ||
      url.pathname.endsWith(':interrupt') ||
      url.pathname.endsWith(':switchDriver')
    )
      return new HttpResponse(null, { status: 204 });
    return HttpResponse.json({ key: 'TH-9', events: [], head: 0 });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
});
afterAll(() => {
  server.close();
});

const last = () => seen[seen.length - 1];

describe('thread writes (AG6b D4)', () => {
  it('creates with an Idempotency-Key and no If-Match', async () => {
    await createThread({ goal: 'Fix it', agent: 'claude' }, 'key-create');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/threads' });
    expect(last()?.headers.get('Idempotency-Key')).toBe('key-create');
    expect(last()?.headers.has('If-Match')).toBe(false);
    expect(last()?.body).toEqual({ goal: 'Fix it', agent: 'claude' });
  });

  it('patches as merge-patch with If-Match from the version and the Idempotency-Key', async () => {
    await patchThread('TH-9', { private: true }, 'key-patch', 4);
    expect(last()).toMatchObject({ method: 'PATCH', path: '/api/v1/threads/TH-9' });
    expect(last()?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(last()?.headers.get('If-Match')).toBe('"4"');
    expect(last()?.headers.get('Idempotency-Key')).toBe('key-patch');
  });

  it.each([
    ['suspend', suspendThread],
    ['resume', resumeThread],
    ['retry', retryThread],
    ['stop', stopThread],
  ] as const)('posts :%s with If-Match and an Idempotency-Key', async (verb, call) => {
    await call('TH-9', 3, 'key-verb');
    expect(last()).toMatchObject({ method: 'POST', path: `/api/v1/threads/TH-9:${verb}` });
    expect(last()?.headers.get('If-Match')).toBe('"3"');
    expect(last()?.headers.get('Idempotency-Key')).toBe('key-verb');
  });

  it('posts :interrupt with an Idempotency-Key only', async () => {
    await interruptThread('TH-9', 'key-int');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/threads/TH-9:interrupt' });
    expect(last()?.headers.has('If-Match')).toBe(false);
    expect(last()?.headers.get('Idempotency-Key')).toBe('key-int');
  });

  it('finishes with If-Match, the result and force', async () => {
    await finishThread('TH-9', 3, { result: 'Merged', force: true }, 'key-fin');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/threads/TH-9:finish' });
    expect(last()?.headers.get('If-Match')).toBe('"3"');
    expect(last()?.body).toEqual({ result: 'Merged', force: true });
  });

  it('continues on another runner with If-Match and only the runner in the body', async () => {
    await continueOnRunner('TH-9', 'build-box', 4, 'key-cont');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/threads/TH-9:continueOnRunner',
    });
    expect(last()?.headers.get('If-Match')).toBe('"4"');
    expect(last()?.headers.get('Idempotency-Key')).toBe('key-cont');
    expect(last()?.body).toEqual({ runner: 'build-box' });
  });

  it('switches the driver', async () => {
    await switchDriver('TH-9', { to: 'console', interrupt: true }, 'key-sw');
    expect(last()).toMatchObject({ path: '/api/v1/threads/TH-9:switchDriver' });
    expect(last()?.body).toEqual({ to: 'console', interrupt: true });
  });

  it('requests, accepts and declines a handover without If-Match', async () => {
    await requestHandover('TH-9', { to: 'u2' }, 'k1');
    await acceptHandover('TH-9', 'k2');
    await declineHandover('TH-9', 'k3');
    expect(seen.map((s) => [s.path, s.headers.has('If-Match')])).toEqual([
      ['/api/v1/threads/TH-9:handover', false],
      ['/api/v1/threads/TH-9:handoverAccept', false],
      ['/api/v1/threads/TH-9:handoverDecline', false],
    ]);
    expect(seen[0]?.body).toEqual({ to: 'u2' });
  });

  it('sends a message with refs and the interrupt flag', async () => {
    await sendMessage('TH-9', { text: 'Hi [[T-205]]', refs: ['T-205'], interrupt: true }, 'k-msg');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/threads/TH-9/messages' });
    expect(last()?.headers.get('Idempotency-Key')).toBe('k-msg');
    expect(last()?.body).toEqual({ text: 'Hi [[T-205]]', refs: ['T-205'], interrupt: true });
  });

  it('manages members and context', async () => {
    await addMember('TH-9', { user_id: 'u2', role: 'viewer' }, 'k1');
    await removeMember('TH-9', 'u2', 'k2');
    await addContext('TH-9', { ref: 'M-40', note: 'Why' }, 'k3');
    await removeContext('TH-9', 'ctx-1', 'k4');
    expect(seen.map((s) => [s.method, s.path])).toEqual([
      ['POST', '/api/v1/threads/TH-9/members'],
      ['DELETE', '/api/v1/threads/TH-9/members/u2'],
      ['POST', '/api/v1/threads/TH-9/context'],
      ['DELETE', '/api/v1/threads/TH-9/context/ctx-1'],
    ]);
  });

  it('resolves an approval, and posts presence', async () => {
    await resolveApproval('TH-9', 'ap-1', { decision: 'deny', message: 'No' }, 'k1');
    await presence('TH-9');
    expect(seen.map((s) => [s.method, s.path])).toEqual([
      ['POST', '/api/v1/threads/TH-9/approvals/ap-1:resolve'],
      ['POST', '/api/v1/threads/TH-9:presence'],
    ]);
    expect(seen[0]?.body).toEqual({ decision: 'deny', message: 'No' });
    expect(seen[1]?.body).toEqual({ kind: 'input' });
  });
});

describe('reads that are not queries', () => {
  it('pages the events after a sequence number', async () => {
    await fetchEvents('TH-9', { after: 40, limit: 200 });
    expect(last()?.path).toBe('/api/v1/threads/TH-9/events');
    expect(new URLSearchParams(last()?.search).get('after')).toBe('40');
    expect(new URLSearchParams(last()?.search).get('limit')).toBe('200');
  });

  it('reads a blob as text', async () => {
    await expect(fetchBlob('TH-9', 'blob-1')).resolves.toBe('line 1\nline 2');
    expect(last()?.path).toBe('/api/v1/threads/TH-9/blobs/blob-1');
  });
});

describe('pool administration', () => {
  it('creates a bucket, updates it with If-Match and sets a credential', async () => {
    await createBucket({ label: 'claude-pool-05', provider: 'anthropic', sharing: 'pooled' }, 'k1');
    await updateBucket('b1', 2, { slots: 3 }, 'k2');
    await setBucketCredential(
      'b1',
      { credential_type: 'claude_oauth_token', secret: 's3cret' },
      'k3',
    );
    expect(seen.map((s) => [s.method, s.path])).toEqual([
      ['POST', '/api/v1/threads/pool/buckets'],
      ['PATCH', '/api/v1/threads/pool/buckets/b1'],
      ['POST', '/api/v1/threads/pool/buckets/b1/credential'],
    ]);
    expect(seen[1]?.headers.get('If-Match')).toBe('"2"');
    expect(seen[2]?.body).toEqual({ credential_type: 'claude_oauth_token', secret: 's3cret' });
  });

  it.each([
    ['204 with no body', () => new HttpResponse(null, { status: 204 })],
    ['200 with no body', () => new HttpResponse(null, { status: 200 })],
    [
      '200 with a bucket body',
      () => HttpResponse.json({ id: 'b1', label: 'claude-pool-05' }, { status: 200 }),
    ],
  ] as const)('accepts %s when setting a credential', async (_name, answer) => {
    server.use(http.post('/api/v1/threads/pool/buckets/b1/credential', () => answer()));
    await expect(
      setBucketCredential('b1', { credential_type: 'claude_oauth_token', secret: 's3cret' }, 'k'),
    ).resolves.not.toThrow();
  });

  it.each(['disable', 'enable', 'drain', 'check'] as const)(
    'posts :%s on a bucket',
    async (verb) => {
      await bucketAction('b1', verb, 'k');
      expect(last()).toMatchObject({
        method: 'POST',
        path: `/api/v1/threads/pool/buckets/b1:${verb}`,
      });
    },
  );

  it('records the pooled-login acceptance', async () => {
    await acceptPooled({ note: 'ok', reference: 'N-9' }, 'k');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/threads/pool/pooled-acceptance',
    });
  });
});
