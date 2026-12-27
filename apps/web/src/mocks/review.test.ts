import type { Proposal, ProposalPage } from '@/shell/review/api';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { decodeCursor, encodeCursor } from './http';
import { mockInbox, resetMockInbox } from './inbox';
import * as realtime from './realtime';
import {
  addMockLoopProposal,
  mockReview,
  moveTarget,
  resetMockReview,
  seedMockLoopProposals,
  settleOps,
} from './review';
import { mockTasks, resetMockTasks } from './tasks';
import { endMockSession, startMockSession } from './state';
import { gwen, maya, mockServer, request, tom } from './test-helpers';

mockServer(() => {
  resetMockTasks();
  resetMockInbox();
  resetMockReview();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-24T09:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});
const list = async (query = ''): Promise<ProposalPage> =>
  (await request(`review/proposals${query ? `?${query}` : ''}`)).json() as Promise<ProposalPage>;
const get = async (key = 'PC-1'): Promise<Proposal> =>
  (await request(`review/proposals/${key}`)).json() as Promise<Proposal>;
function stored(key = 'PC-1'): Proposal {
  const p = mockReview.items.get(key);
  if (!p) throw new Error(`Missing ${key}`);
  return p;
}
const decide = (
  key: string,
  action = 'approve',
  body: unknown = {},
  version = stored(key).version,
  idempotencyKey?: string,
) =>
  request(`review/proposals/${key}:${action}`, 'POST', body, {
    'If-Match': `"${String(version)}"`,
    ...(idempotencyKey ? { 'Idempotency-Key': idempotencyKey } : {}),
  });
const inbox = (user = maya) => [...(mockInbox.items.get(user)?.values() ?? [])];
async function expectProblem(response: Response, status: number, code: string) {
  expect(response.status).toBe(status);
  expect(response.headers.get('Content-Type')).toContain('application/problem+json');
  expect(await response.json()).toMatchObject({ status, code });
}

describe('review mock reads', () => {
  it('@SHL-FR-60 seeds stable fictional proposals of every class with sources, policy and decision records', async () => {
    const p = await get();
    expect(mockReview.items.size).toBe(11);
    expect(p).toMatchObject({
      kind: 'tasks.edit',
      class: 'entity_patch',
      target_ref: 'T-1',
      base_version: mockTasks.items.get('T-1')?.version,
      confidence: 0.82,
      reviewers: [maya, tom],
      proposer: {
        type: 'agent',
        user_id: maya,
        agent: { kind: 'thread', ref: 'TH-7', provider: 'claude_code' },
      },
      sources: [
        { url: 'https://www.acme.example/about', label: expect.any(String) as unknown },
        { url: 'https://news.example/acme-raises', quote: expect.any(String) as unknown },
      ],
    });
    expect(p.policy_outcome).toMatchObject({
      mode: 'direct_above',
      min_confidence: 0.8,
      guards: expect.arrayContaining([expect.objectContaining({ passed: false })]) as unknown,
      outcome: 'proposed',
    });
    expect((await get('PC-9')).policy_outcome).toEqual({
      mode: 'direct_above',
      guards: [
        { name: 'only_empty_fields', passed: true },
        { name: 'min_sources', passed: true },
      ],
      outcome: 'apply_direct',
      min_confidence: 0.8,
    });
    expect(await get('PC-7')).toMatchObject({
      state: 'rejected',
      decision: { reason_code: 'not_needed', note: expect.any(String) as unknown },
    });
    expect(await get('PC-10')).toMatchObject({ state: 'failed', op: 'retry' });
    expect(await get('PC-8')).toMatchObject({
      class: 'outbound_action',
      diff: { channel: 'linkedin', limit: 3000, recipients: expect.any(Array) as unknown },
    });
    const ids = [...mockReview.items.values()].map((p) => p.id);
    resetMockReview();
    expect([...mockReview.items.values()].map((p) => p.id)).toEqual(ids);
  });
  it('@SHL-FR-60 defaults to all non-test states, newest first, with null diff and transitions', async () => {
    const page = await list();
    expect(page.items).toHaveLength(10);
    expect(page.items.map((p) => p.key)).toEqual(
      [...mockReview.items.values()]
        .filter((p) => !p.test)
        .sort((a, b) => b.created_at.localeCompare(a.created_at) || b.id.localeCompare(a.id))
        .map((p) => p.key),
    );
    for (const p of page.items) {
      expect(p.diff).toBeNull();
      expect(p.transitions).toBeNull();
    }
    expect(page.next_cursor).toBeNull();
  });
  it.each([
    ['state=pending', ['PC-1', 'PC-2', 'PC-3', 'PC-8', 'PC-11']],
    ['source=TH-7', ['PC-1', 'PC-3']],
    ['kind=tasks.describe', ['PC-2']],
    ['target=T-1&state=pending', ['PC-1', 'PC-11']],
    ['state=pending&reviewer=me', ['PC-1', 'PC-2', 'PC-3', 'PC-8']],
    ['state=auto_applied', ['PC-9']],
    ['test=false&source=TH-9', []],
  ])('@SHL-FR-60 applies filter %s', async (query, keys) => {
    expect((await list(query)).items.map((p) => p.key).sort()).toEqual([...keys].sort());
  });
  it('@SHL-FR-60 binds reviewer=me to the current viewer, rather than admin standing', async () => {
    startMockSession(tom);
    expect((await list('reviewer=me&state=pending')).items.map((p) => p.key).sort()).toEqual([
      'PC-1',
      'PC-11',
      'PC-2',
      'PC-8',
    ]);
    expect((await list('target=t-1')).items.every((p) => p.target_ref === 'T-1')).toBe(true);
  });
  it.each([
    'state=bad',
    'reviewer=someone',
    'test=yes',
    'test=1',
    'limit=0',
    'limit=201',
    'limit=1.5',
    'limit=-1',
    'limit=no',
    'limit=',
    'extra=1',
    'state=pending&state=failed',
    'source=TH-7&source=TH-7',
    'target=no',
    'cursor=no',
  ])('@SHL-FR-60 rejects query %s with 400 invalid_query', async (query) => {
    await expectProblem(await request(`review/proposals?${query}`), 400, 'invalid_query');
  });
  it('@SHL-FR-60 defaults to 50 rows and accepts limits from 1 through 200', async () => {
    const first = stored();
    for (let n = 12; n <= 215; n++)
      mockReview.items.set(`PC-${String(n)}`, {
        ...first,
        key: `PC-${String(n)}`,
        ref: `PC-${String(n)}`,
        id: `0198f0c0-3000-7000-8000-${String(n).padStart(12, '0')}`,
      });
    expect((await list()).items).toHaveLength(50);
    expect((await list('limit=200')).items).toHaveLength(200);
    expect((await list('limit=1')).items).toHaveLength(1);
  });
  it('@SHL-FR-60 pages by created_at and id even after the boundary is removed and filters bind the cursor', async () => {
    const ordered = (await list()).items.map((p) => p.key);
    // Force a tie to exercise the id part of the keyset.
    stored('PC-11').created_at = stored('PC-10').created_at;
    const expected = (await list()).items.map((p) => p.key);
    const first = await list('limit=3');
    const boundary = first.items.at(-1);
    expect(boundary).toBeDefined();
    expect(decodeCursor(first.next_cursor ?? '')).toMatchObject({
      filters: expect.any(Object) as unknown,
      at: boundary?.created_at,
      id: boundary?.id,
    });
    mockReview.items.delete(boundary?.key ?? '');
    const inserted = {
      ...stored(),
      key: 'PC-99',
      ref: 'PC-99',
      created_at: '2026-10-24T10:00:00Z',
    };
    mockReview.items.set(inserted.key, inserted);
    const seen = [...first.items];
    let cursor = first.next_cursor;
    while (cursor) {
      const page = await list(`limit=3&cursor=${encodeURIComponent(cursor)}`);
      seen.push(...page.items);
      cursor = page.next_cursor;
    }
    expect(seen.map((p) => p.key)).toEqual(expected);
    expect(ordered).toHaveLength(10);
    await expectProblem(
      await request(
        `review/proposals?state=pending&cursor=${encodeURIComponent(first.next_cursor ?? '')}`,
      ),
      400,
      'cursor_mismatch',
    );
  });
  it('@SHL-FR-60 validates cursor fields and accepts equivalent normalized filters', async () => {
    await expectProblem(
      await request(
        `review/proposals?cursor=${encodeCursor({ filters: {}, at: 'bad', id: 'not-a-uuid' })}`,
      ),
      400,
      'invalid_query',
    );
    const first = await list('limit=1');
    expect(
      (
        await request(
          `review/proposals?test=false&limit=2&cursor=${encodeURIComponent(first.next_cursor ?? '')}`,
        )
      ).status,
    ).toBe(200);
  });
  it('@SHL-FR-60 reads detail by case-insensitive key or UUID with ETag and history', async () => {
    const r = await request('review/proposals/pc-1');
    expect(r.headers.get('ETag')).toBe('"1"');
    const p = (await r.json()) as Proposal;
    expect(p.diff).toBeTruthy();
    expect(p.transitions).toEqual(expect.any(Array) as unknown);
    expect(await get(p.id)).toEqual(p);
    for (const key of ['PC-999', 'T-1', 'bad'])
      await expectProblem(await request(`review/proposals/${key}`), 404, 'not_found');
  });
  it('@SHL-FR-57 lists test PC-6 only with its source and test=true and never raises its Inbox item', async () => {
    for (const query of [
      '',
      'source=TH-9',
      'test=false',
      'test=true',
      'source=TH-7&test=true',
      'state=pending',
      'reviewer=me',
    ])
      expect((await list(query)).items.some((p) => p.key === 'PC-6')).toBe(false);
    expect((await list('source=TH-9&test=true')).items.map((p) => p.key)).toEqual(['PC-6']);
    expect(await get('PC-6')).toMatchObject({ test: true, state: 'pending' });
    expect(inbox().some((i) => i.source_ref === 'PC-6')).toBe(false);
    await expectProblem(await decide('PC-6'), 409, 'conflict');
  });
  it('@SHL-FR-60 logs reads, query strings and delayed requests', async () => {
    mockReview.delayMs = 5;
    await list('state=pending&reviewer=me');
    expect(mockReview.requests.at(-1)).toMatchObject({
      method: 'GET',
      path: '/api/v1/review/proposals',
      body: undefined,
      ifMatch: null,
      idempotencyKey: null,
    });
    expect(mockReview.requests.at(-1)?.query.get('state')).toBe('pending');
  });
});

describe('review mock decisions', () => {
  it('@SHL-FR-62 requires a session and a valid CSRF token', async () => {
    await expectProblem(
      await request(
        'review/proposals/PC-1:approve',
        'POST',
        {},
        { 'X-CSRF-Token': 'bad', 'If-Match': '"1"' },
      ),
      403,
      'forbidden',
    );
    endMockSession();
    await expectProblem(await request('review/proposals'), 401, 'unauthenticated');
    await expectProblem(await request('review/proposals/PC-1'), 401, 'unauthenticated');
    await expectProblem(
      await request('review/proposals/PC-1:approve', 'POST', {}),
      401,
      'unauthenticated',
    );
  });
  it.each(['approve', 'reject', 'retry', 'revert'])(
    '@SHL-FR-62 requires If-Match on %s',
    async (action) => {
      const key = action === 'retry' ? 'PC-4' : action === 'revert' ? 'PC-5' : 'PC-1';
      await expectProblem(
        await request(
          `review/proposals/${key}:${action}`,
          'POST',
          action === 'reject' ? { reason_code: 'wrong' } : {},
        ),
        428,
        'precondition_required',
      );
      await expectProblem(
        await decide(key, action, action === 'reject' ? { reason_code: 'wrong' } : {}, 99),
        412,
        'version_conflict',
      );
    },
  );
  it.each(['approve', 'reject', 'retry'])(
    '@SHL-FR-66 restricts %s to reviewer or admin and denies a guest',
    async (action) => {
      const key = action === 'retry' ? 'PC-4' : 'PC-3',
        body = action === 'reject' ? { reason_code: 'wrong' } : {};
      startMockSession(tom);
      await expectProblem(await decide(key, action, body), 403, 'forbidden');
      startMockSession(gwen);
      stored(key).reviewers.push(gwen);
      await expectProblem(await decide(key, action, body), 403, 'forbidden');
    },
  );
  it('@SHL-FR-66 permits an additional reviewer and admin outside reviewer=me', async () => {
    startMockSession(tom);
    expect((await decide('PC-1')).status).toBe(200);
    startMockSession(maya);
    expect((await decide('PC-11', 'reject', { reason_code: 'wrong' })).status).toBe(200);
  });
  it('@SHL-FR-64 permits a non-reviewer target writer to revert and refuses a guest', async () => {
    startMockSession(gwen);
    await expectProblem(await decide('PC-5', 'revert'), 403, 'forbidden');
    startMockSession(tom);
    expect((await decide('PC-5', 'revert')).status).toBe(200);
  });
  it.each(['approve', 'reject', 'retry', 'revert'])(
    '@SHL-FR-62 refuses %s in the wrong state and during any op',
    async (action) => {
      const body = action === 'reject' ? { reason_code: 'wrong' } : {};
      await expectProblem(await decide('PC-7', action, body), 409, 'conflict');
      const key = action === 'retry' ? 'PC-4' : action === 'revert' ? 'PC-5' : 'PC-1';
      stored(key).op = 'retry';
      await expectProblem(await decide(key, action, body), 409, 'conflict');
      await expectProblem(await decide('PC-10', 'retry'), 409, 'conflict');
    },
  );
  it('@SHL-FR-62 refuses policy intents and unknown proposal keys', async () => {
    stored().decided_by = 'policy';
    for (const action of ['approve', 'reject'])
      await expectProblem(
        await decide('PC-1', action, action === 'reject' ? { reason_code: 'other' } : {}),
        409,
        'conflict',
      );
    await expectProblem(
      await request('review/proposals/PC-999:approve', 'POST', {}, { 'If-Match': '"1"' }),
      404,
      'not_found',
    );
  });
  it.each([
    ['PC-3', { edits: {} }],
    ['PC-8', { edits: {} }],
    ['PC-1', { edits: { status: 'closed' } }],
    ['PC-1', { edits: [] }],
    ['PC-1', { edits: 'bad' }],
    ['PC-1', { note: 'x'.repeat(2001) }],
    ['PC-1', { target_version: 0 }],
    ['PC-1', { target_version: 1.2 }],
  ])('@SHL-FR-62 validates edits, notes and target_version for %s %j', async (key, body) => {
    await expectProblem(await decide(key, 'approve', body), 422, 'validation_failed');
    expect(stored(key).state).toBe('pending');
  });
  it('@SHL-FR-62 validates rejection reason, detail code and note', async () => {
    for (const body of [
      {},
      { reason_code: 'unknown' },
      { reason_code: 'other', detail_code: 'Bad-Code' },
      { reason_code: 'other', note: 'x'.repeat(2001) },
    ])
      await expectProblem(await decide('PC-1', 'reject', body), 422, 'validation_failed');
  });
  it('@SHL-FR-62 counts Unicode note characters like Rust, accepting exactly 2000', async () => {
    expect(
      (await decide('PC-1', 'reject', { reason_code: 'other', note: '😀'.repeat(2000) })).status,
    ).toBe(200);
  });
  it('@SHL-FR-62 applies a patch, records inverse and transitions, updates the task and sends a change', async () => {
    const notify = vi.spyOn(realtime, 'emitNotify'),
      change = vi.spyOn(realtime, 'commitChange');
    const before = mockTasks.items.get('T-1');
    const r = await decide('PC-1', 'approve', { note: 'Checked the sources' }, 1, 'decision-key');
    expect(r.status).toBe(200);
    const p = (await r.json()) as Proposal;
    expect(p).toMatchObject({
      state: 'applied',
      op: null,
      decision: { by: { type: 'user', user_id: maya }, edited: false, note: 'Checked the sources' },
      applied: { at: expect.any(String) as unknown, version: (before?.version ?? 0) + 1 },
    });
    expect(r.headers.get('ETag')).toBe(`"${String(p.version)}"`);
    expect(p.transitions?.map((t) => [t.from, t.to])).toEqual([
      ['pending', 'approved'],
      ['approved', 'applied'],
    ]);
    expect(mockTasks.items.get('T-1')?.title).toBe(
      p.diff?.class === 'entity_patch' ? p.diff.rows[0]?.after : 'missing',
    );
    expect(change).toHaveBeenCalledWith(
      ['entity:T-1', 'collection:tasks'],
      expect.objectContaining({ ref: 'T-1', op: 'updated' }),
    );
    expect(notify).toHaveBeenCalledWith('user:me', { kind: 'review.proposal.applied' });
    expect(mockReview.requests.at(-1)).toMatchObject({
      method: 'POST',
      path: '/api/v1/review/proposals/PC-1:approve',
      body: { note: 'Checked the sources' },
      ifMatch: '"1"',
      idempotencyKey: 'decision-key',
    });
    expect('inverse' in p).toBe(false);
    expect('edits' in p).toBe(false);
  });
  it('@SHL-FR-63 stale approve bumps only the proposal marker then rebase applies the retained edits', async () => {
    const before = await get();
    moveTarget('T-1');
    const edits = { title: 'Title checked by Maya' },
      body = { edits, note: 'Keep my review' };
    const r = await decide('PC-1', 'approve', body);
    expect(r.status).toBe(409);
    expect(r.headers.get('ETag')).toBe('"2"');
    expect(await r.json()).toMatchObject({
      code: 'proposal_stale',
      current: { version: 2, fields: { title: mockTasks.items.get('T-1')?.title } },
    });
    const stale = await get();
    expect(stale).toMatchObject({
      state: 'pending',
      version: 2,
      stale_at: expect.any(String) as unknown,
    });
    expect(stale.decision).toBeNull();
    expect(stale.diff).toEqual(before.diff);
    const applied = (await (
      await decide('PC-1', 'approve', { ...body, target_version: 2 }, 2)
    ).json()) as Proposal;
    expect(applied).toMatchObject({
      state: 'applied',
      stale_at: null,
      base_version: 2,
      decision: { edited: true, note: body.note, rebased_from: 1 },
    });
    expect(applied.diff).toMatchObject({
      rows: [
        {
          after: edits.title,
          edited: true,
          proposed: before.diff?.class === 'entity_patch' ? before.diff.rows[0]?.after : undefined,
        },
      ],
    });
    expect(mockTasks.items.get('T-1')?.title).toBe(edits.title);
  });
  it('@SHL-FR-63 stale retry keeps the proposal version and can rebase through :retry', async () => {
    const version = stored('PC-4').version;
    moveTarget('T-2');
    const r = await decide('PC-4', 'retry');
    expect(r.status).toBe(409);
    expect(r.headers.get('ETag')).toBe(`"${String(version)}"`);
    expect(await r.json()).toMatchObject({
      code: 'proposal_stale',
      current: { version: 2, fields: expect.any(Object) as unknown },
    });
    expect(stored('PC-4').version).toBe(version);
    const p = (await (
      await decide('PC-4', 'retry', { target_version: 2 }, version)
    ).json()) as Proposal;
    expect(p).toMatchObject({ state: 'applied', base_version: 2, decision: { rebased_from: 1 } });
  });
  it('@SHL-FR-63 refuses a mismatching rebase and leaves edits and base_version untouched', async () => {
    moveTarget('T-1');
    const r = await decide('PC-1', 'approve', {
      target_version: 99,
      edits: { title: 'Unstored' },
      note: 'Unstored',
    });
    await expectProblem(r, 409, 'proposal_stale');
    expect(stored().base_version).toBe(1);
    expect(stored().decision).toBeNull();
  });
  it('@SHL-FR-62 stores long text separately and supports edited apply, stale and revert conflicts', async () => {
    const before = (await get('PC-2')).diff;
    moveTarget('T-2');
    await expectProblem(await decide('PC-2'), 409, 'proposal_stale');
    const r = await decide('PC-2', 'approve', {
      target_version: 2,
      edits: { description: '# Reviewed\n\nA useful paragraph.' },
    });
    const p = (await r.json()) as Proposal;
    expect(p.diff).toMatchObject({
      class: 'long_text',
      after_md: '# Reviewed\n\nA useful paragraph.',
      proposed_md: before?.class === 'long_text' ? before.after_md : undefined,
    });
    expect(mockTasks.items.get('T-2')?.version).toBe(3);
    expect((await decide('PC-2', 'revert')).status).toBe(200);
    expect(mockTasks.items.get('T-2')?.version).toBe(4);
    resetMockReview();
    moveTarget('T-2');
    await expectProblem(await decide('PC-4', 'retry'), 409, 'proposal_stale');
  });
  it('@SHL-FR-62 creates a task with created_ref and can revert the creation', async () => {
    const r = await decide('PC-3');
    const p = (await r.json()) as Proposal;
    expect(p.state).toBe('applied');
    const ref = p.applied?.created_ref ?? '';
    expect(ref).toMatch(/^T-\d+$/);
    expect(mockTasks.items.get(ref)).toMatchObject({
      title: expect.any(String) as unknown,
      status: 'todo',
    });
    expect((await decide('PC-3', 'revert')).status).toBe(200);
    expect(mockTasks.items.has(ref)).toBe(false);
  });

  it('@SHL-FR-64 refuses reverting a creation after its created task moves and returns current values', async () => {
    const applied = (await (await decide('PC-3')).json()) as Proposal;
    const ref = applied.applied?.created_ref ?? '';
    stored('PC-3').target_ref = null;
    moveTarget(ref);
    const task = mockTasks.items.get(ref);
    expect(task).toBeDefined();
    const response = await decide('PC-3', 'revert');
    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({
      code: 'revert_conflict',
      current: { version: task?.version, fields: { title: 'Launch checklist', status: 'todo' } },
    });
    expect(stored('PC-3').state).toBe('applied');
    expect(mockTasks.items.get(ref)).toEqual(task);
  });
  it('@SHL-FR-62 records a failed apply for its actor then a retry applies the same edits', async () => {
    startMockSession(tom);
    mockReview.failNextApply = true;
    const p = (await (
      await decide('PC-1', 'approve', { edits: { title: 'Tom reviewed' } })
    ).json()) as Proposal;
    expect(p).toMatchObject({ state: 'failed', error: { code: 'apply_failed' } });
    expect(inbox(tom)).toContainEqual(
      expect.objectContaining({
        type_id: 'review.apply_failed',
        title: 'PC-1 could not be applied',
        severity: 'bad',
        lifecycle: 'event',
        source_ref: 'PC-1',
        subject_ref: 'T-1',
      }),
    );
    expect(
      inbox(maya).some((i) => i.type_id === 'review.apply_failed' && i.source_ref === 'PC-1'),
    ).toBe(false);
    expect(mockTasks.items.get('T-1')?.version).toBe(1);
    expect((await decide('PC-1', 'retry')).status).toBe(200);
    expect(mockTasks.items.get('T-1')?.title).toBe('Tom reviewed');
    expect(stored().state).toBe('applied');
  });
  it('@SHL-FR-62 a failed retry keeps state without a failed-to-failed transition and notifies the retrier', async () => {
    const history = stored('PC-4').transitions?.length ?? 0;
    const version = stored('PC-4').version;
    mockReview.failNextApply = true;
    await decide('PC-4', 'retry');
    expect(stored('PC-4')).toMatchObject({
      state: 'failed',
      op: null,
      error: { code: 'apply_failed' },
    });
    expect(stored('PC-4').version).toBeGreaterThan(version);
    expect(stored('PC-4').transitions).toHaveLength(history);
    expect(
      inbox().filter((i) => i.type_id === 'review.apply_failed' && i.source_ref === 'PC-4'),
    ).toHaveLength(2);
  });
  it.each(['wrong', 'low_quality', 'not_needed', 'duplicate', 'other'])(
    '@SHL-FR-62 rejects with reason %s, detail and note and resolves only its own requests',
    async (reason_code) => {
      const p = (await (
        await decide('PC-1', 'reject', {
          reason_code,
          detail_code: 'source_outdated',
          note: 'Checked',
        })
      ).json()) as Proposal;
      expect(p).toMatchObject({
        state: 'rejected',
        decision: { reason_code, detail_code: 'source_outdated', note: 'Checked', edited: false },
      });
      for (const user of [maya, tom])
        expect(
          inbox(user)
            .filter((i) => i.source_ref === 'PC-1' && i.type_id === 'review.request')
            .every((i) => i.state === 'resolved'),
        ).toBe(true);
      expect(inbox().some((i) => i.source_ref === 'PC-2' && i.state === 'open')).toBe(true);
    },
  );
  it.each(['PC-5', 'PC-9'])('@SHL-FR-64 reverts %s using its inverse', async (key) => {
    const p = stored(key),
      ref = p.target_ref ?? '',
      before = mockTasks.items.get(ref);
    const reverted = (await (await decide(key, 'revert', { note: 'Undo' })).json()) as Proposal;
    expect(reverted.state).toBe('reverted');
    expect(reverted.op).toBeNull();
    expect(mockTasks.items.get(ref)?.version).toBe((before?.version ?? 0) + 1);
    if (p.diff?.class === 'entity_patch')
      for (const row of p.diff.rows)
        expect(mockTasks.items.get(ref)?.[row.field as 'title' | 'status']).toBe(row.before);
  });
  it('@SHL-FR-64 refuses revert after another target change and exposes current fields', async () => {
    moveTarget('T-3');
    const r = await decide('PC-5', 'revert');
    expect(r.status).toBe(409);
    expect(await r.json()).toMatchObject({
      code: 'revert_conflict',
      current: { version: 2, fields: { title: mockTasks.items.get('T-3')?.title } },
    });
    expect(stored('PC-5')).toMatchObject({ state: 'applied', op: null });
  });
  it('@SHL-FR-64 refuses outbound and expired reverts but allows exactly 30 days', async () => {
    const p = stored('PC-5');
    p.class = 'outbound_action';
    await expectProblem(await decide(p.key, 'revert'), 409, 'conflict');
    p.class = 'entity_patch';
    p.applied = { at: new Date(Date.now() - 30 * 86400_000 - 1).toISOString(), version: 1 };
    await expectProblem(await decide(p.key, 'revert'), 409, 'conflict');
    p.applied.at = new Date(Date.now() - 30 * 86400_000).toISOString();
    expect((await decide(p.key, 'revert')).status).toBe(200);
  });
  it('@SHL-FR-62 replays idempotent decisions without applying twice, even concurrently', async () => {
    const first = await decide('PC-1', 'approve', {}, 1, 'same');
    const body: unknown = await first.json();
    const version = mockTasks.items.get('T-1')?.version;
    const replay = await decide('PC-1', 'approve', {}, 1, 'same');
    expect(await replay.json()).toEqual(body);
    expect(replay.headers.get('ETag')).toBe(first.headers.get('ETag'));
    expect(mockTasks.items.get('T-1')?.version).toBe(version);
    await expectProblem(
      await decide('PC-1', 'approve', { note: 'different' }, 1, 'same'),
      422,
      'idempotency_key_reused',
    );
    const a = decide('PC-8', 'approve', {}, 1, 'parallel'),
      b = decide('PC-8', 'approve', {}, 1, 'parallel');
    const replies = await Promise.all([a, b]);
    expect(await replies[0].json()).toEqual(await replies[1].json());
  });
  it.each([
    ['PC-1', 'approve', 'approved', 'apply'],
    ['PC-4', 'retry', 'failed', 'retry'],
    ['PC-5', 'revert', 'applied', 'revert'],
  ] as const)(
    '@SHL-FR-62 holds %s %s and settles successfully with notices',
    async (key, action, state, op) => {
      mockReview.holdOps = true;
      const r = await decide(key, action);
      expect(r.status).toBe(200);
      expect(await r.json()).toMatchObject({ state, op });
      const notify = vi.spyOn(realtime, 'emitNotify');
      settleOps();
      expect(stored(key)).toMatchObject({
        state: action === 'revert' ? 'reverted' : 'applied',
        op: null,
      });
      expect(notify).toHaveBeenCalledWith('user:me', {
        kind: `review.proposal.${action === 'revert' ? 'reverted' : 'applied'}`,
      });
    },
  );
  it('@SHL-FR-62 settles held success silently and clears the seeded running retry', async () => {
    mockReview.holdOps = true;
    await decide('PC-1');
    const notify = vi.spyOn(realtime, 'emitNotify');
    settleOps({ notify: false });
    expect(stored().state).toBe('applied');
    expect(stored('PC-10').op).toBeNull();
    expect(notify).not.toHaveBeenCalled();
  });
  it.each(['retry', 'revert'] as const)(
    '@SHL-FR-62 settles a held %s failure without a transition or Inbox item',
    async (action) => {
      mockReview.holdOps = true;
      const key = action === 'retry' ? 'PC-4' : 'PC-5';
      await decide(key, action);
      const version = stored(key).version,
        history = structuredClone(stored(key).transitions),
        items = inbox().length;
      const notify = vi.spyOn(realtime, 'emitNotify');
      settleOps({ outcome: 'failure', notify: false });
      expect(stored(key).op).toBeNull();
      expect(stored(key).version).toBe(version + 1);
      expect(stored(key).error).toBeTruthy();
      expect(stored(key).transitions).toEqual(history);
      expect(inbox()).toHaveLength(items);
      expect(notify).not.toHaveBeenCalled();
    },
  );
  it('@SHL-FR-62 seeds exact request conditions and apply-failed events without duplicating PC-1', async () => {
    const requests = inbox().filter((i) => i.type_id === 'review.request');
    expect(requests.map((i) => i.source_ref).sort()).toEqual(['PC-1', 'PC-2', 'PC-3', 'PC-8']);
    for (const item of requests)
      expect(item).toMatchObject({
        title: `Review ${item.source_ref ?? ''}`,
        dedupe_key: `review:${item.source_ref ?? ''}`,
        lifecycle: 'condition',
        done_allowed: false,
        severity: 'warn',
        primary_action: 'review',
      });
    expect(inbox()).toContainEqual(
      expect.objectContaining({
        source_ref: 'PC-4',
        title: 'PC-4 could not be applied',
        severity: 'bad',
        lifecycle: 'event',
      }),
    );
    expect(
      inbox(tom)
        .filter((i) => i.type_id === 'review.request')
        .map((i) => i.source_ref)
        .sort(),
    ).toEqual(['PC-1', 'PC-11', 'PC-2', 'PC-8']);
    await decide('PC-1');
    expect(
      inbox()
        .filter((i) => i.source_ref === 'PC-1' && i.type_id === 'review.request')
        .every((i) => i.state === 'resolved'),
    ).toBe(true);
  });
  it('@SHL-FR-62 sends notices to a reviewer or accountable viewer and not an unrelated viewer', async () => {
    const notify = vi.spyOn(realtime, 'emitNotify');
    // Maya is accountable for PC-11 despite only Tom reviewing it.
    await decide('PC-11', 'reject', { reason_code: 'wrong' });
    expect(notify).toHaveBeenCalledWith('user:me', { kind: 'review.proposal.rejected' });
    startMockSession(tom);
    notify.mockClear();
    stored('PC-5').reviewers = [maya];
    await decide('PC-5', 'revert');
    expect(notify.mock.calls.some(([, frame]) => frame.kind.startsWith('review.proposal.'))).toBe(
      false,
    );
  });
});

describe('review operation recovery', () => {
  it('@SHL-FR-63 replays a stale approval and its recovery ETag after a lost answer', async () => {
    moveTarget('T-1');
    const first = await decide('PC-1', 'approve', { note: 'Keep this note' }, 1, 'stale-key');
    const problem: unknown = await first.json();
    const second = await decide('PC-1', 'approve', { note: 'Keep this note' }, 1, 'stale-key');
    expect(second.status).toBe(409);
    expect(second.headers.get('ETag')).toBe('"2"');
    expect(await second.json()).toEqual(problem);
    expect(stored().version).toBe(2);
  });

  it('@SHL-FR-62 returns the effective edited diff while application is held or fails', async () => {
    mockReview.holdOps = true;
    const p = (await (
      await decide('PC-1', 'approve', { edits: { title: 'Reviewed title' } })
    ).json()) as Proposal;
    expect(p.diff).toMatchObject({
      rows: [{ after: 'Reviewed title', edited: true, proposed: 'Acme launch task' }],
    });
    expect(mockTasks.items.get('T-1')?.version).toBe(1);
    settleOps({ outcome: 'failure', notify: false });
    expect(stored()).toMatchObject({ state: 'failed', op: null });
    expect(stored().diff).toEqual(p.diff);
  });

  it('@SHL-FR-62 emits one notice per silently recorded held failure when notification is requested', async () => {
    mockReview.holdOps = true;
    await decide('PC-4', 'retry');
    const notify = vi.spyOn(realtime, 'emitNotify');
    settleOps({ outcome: 'failure' });
    // PC-4 and the fixture PC-10 are the only operations settling.
    expect(
      notify.mock.calls.filter(([, frame]) => frame.kind === 'review.proposal.failed'),
    ).toHaveLength(2);
  });

  it('@SHL-FR-64 does not overwrite a target that moves while a revert is held', async () => {
    mockReview.holdOps = true;
    await decide('PC-5', 'revert');
    moveTarget('T-3');
    const before = structuredClone(mockTasks.items.get('T-3'));
    settleOps({ notify: false });
    expect(mockTasks.items.get('T-3')).toEqual(before);
    expect(stored('PC-5')).toMatchObject({
      state: 'applied',
      op: null,
      error: { code: 'revert_conflict' },
    });
  });

  it('@SHL-FR-64 checks long-text revert conflicts without changing the stored Markdown', async () => {
    const before = mockReview.longText.get('T-2');
    await decide('PC-2');
    const applied = mockReview.longText.get('T-2');
    expect(applied).not.toBe(before);
    moveTarget('T-2');
    const r = await decide('PC-2', 'revert');
    expect(r.status).toBe(409);
    expect(await r.json()).toMatchObject({
      code: 'revert_conflict',
      current: { fields: { description: applied } },
    });
    expect(mockReview.longText.get('T-2')).toBe(applied);
  });

  it('@SHL-FR-62 reset reopens request conditions and removes previous failure events', async () => {
    await decide('PC-1', 'reject', { reason_code: 'wrong' });
    mockReview.failNextApply = true;
    await decide('PC-2');
    resetMockReview();
    expect(
      inbox()
        .filter((i) => i.type_id === 'review.request' && i.state === 'open')
        .map((i) => i.source_ref)
        .sort(),
    ).toEqual(['PC-1', 'PC-2', 'PC-3', 'PC-8']);
    expect(
      inbox()
        .filter((i) => i.type_id === 'review.apply_failed')
        .map((i) => i.source_ref),
    ).toEqual(['PC-4']);
    expect(mockReview.requests).toEqual([]);
  });
});

describe('review fixture chronology and attribution', () => {
  it('@SHL-FR-60 keeps run attribution and decision timestamps consistent with the proposal', () => {
    for (const p of mockReview.items.values()) {
      if (p.source_ref !== 'user') {
        expect(p.proposer.type).toBe('agent');
        if (p.proposer.type === 'agent') expect(p.proposer.agent.ref).toBe(p.source_ref);
      }
      if (p.decision)
        expect(Date.parse(p.decision.at)).toBeGreaterThanOrEqual(Date.parse(p.created_at));
      if (p.applied)
        expect(Date.parse(p.applied.at)).toBeGreaterThanOrEqual(Date.parse(p.created_at));
    }
  });
});

describe('review target reference grammar', () => {
  it.each(['T1-1', 'TOOLONG-1', 'T-1000000000000', 'T-1/run-0', 'M-1@4294967296s', 'N-1#'])(
    '@SHL-FR-60 rejects a target outside the shared reference grammar: %s',
    async (target) => {
      await expectProblem(
        await request(`review/proposals?target=${encodeURIComponent(target)}`),
        400,
        'invalid_query',
      );
    },
  );
  it.each(['stripe:acme:cus_1', 'M-41@100s', 'L-3/run-42', 'N-4#b7f3'])(
    '@SHL-FR-60 accepts a well-formed but unmatched target: %s',
    async (target) => {
      const r = await request(`review/proposals?target=${encodeURIComponent(target)}`);
      expect(r.status).toBe(200);
      expect(await r.json()).toEqual({ items: [], next_cursor: null });
    },
  );
});

describe('review server precondition ordering', () => {
  it.each(['approve', 'retry', 'revert'])(
    '@SHL-FR-62 checks state before version for %s, like decide.rs',
    async (action) => {
      await expectProblem(await decide('PC-7', action, {}, 999), 409, 'conflict');
    },
  );
  it('@SHL-FR-62 checks the version before state for rejection', async () => {
    await expectProblem(
      await decide('PC-7', 'reject', { reason_code: 'wrong' }, 999),
      412,
      'version_conflict',
    );
  });
  it('@SHL-FR-64 records a refused revert attempt durably without adding a transition', async () => {
    const before = stored('PC-5').version;
    const transitions = structuredClone(stored('PC-5').transitions);
    moveTarget('T-3');
    await expectProblem(await decide('PC-5', 'revert'), 409, 'revert_conflict');
    expect(stored('PC-5')).toMatchObject({
      state: 'applied',
      op: null,
      version: before + 2,
      error: { code: 'revert_conflict' },
    });
    expect(stored('PC-5').transitions).toEqual(transitions);
  });
});

describe('loop proposals (AG7b D8)', () => {
  beforeEach(() => {
    seedMockLoopProposals();
  });

  it('addMockLoopProposal adds a pending field proposal that can be decided', async () => {
    const p = addMockLoopProposal(40);
    expect(p).toMatchObject({ key: 'PC-40', kind: 'loops.field_update', state: 'pending' });
    const response = await decide('PC-40');
    expect(response.status).toBe(200);
    expect(stored('PC-40').state).toBe('applied');
  });

  it('approves an outbound post and a long text that have no versioned target, never stale', async () => {
    addMockLoopProposal(41, {
      class: 'outbound_action',
      kind: 'loops.post_draft',
      target_ref: null,
      base_version: null,
      diff: { class: 'outbound_action', channel: 'X', text: 'Hello' },
    });
    addMockLoopProposal(42, {
      class: 'long_text',
      kind: 'loops.text_edit',
      target_ref: null,
      base_version: null,
      diff: { class: 'long_text', field: 'body', before_md: 'a', after_md: 'b' },
    });
    for (const key of ['PC-41', 'PC-42']) {
      const response = await decide(key);
      expect(response.status).toBe(200);
      expect(stored(key).state).toBe('applied');
    }
  });

  it('answers 409 proposal_stale with the current fields and a recovery ETag, and approves against them', async () => {
    mockReview.staleNext = true;
    const stale = await decide('PC-14');
    await expectProblem(stale, 409, 'proposal_stale');
    expect(stale.headers.get('ETag')).toBe('"2"');
    const again = await decide('PC-14', 'approve', { target_version: 1 }, 2);
    expect(again.status).toBe(200);
  });
});
