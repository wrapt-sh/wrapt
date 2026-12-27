import type { Paths } from '@wrapt/api-client/client';
import { describe, expect, it } from 'vitest';
import { mockNotes, resetMockNotes } from './notes';
import { mockReview, resetMockNoteProposals } from './review';
import { mockServer, request } from './test-helpers';

type Page =
  Paths['/api/v1/review/proposals']['get']['responses'][200]['content']['application/json'];
type Proposal =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];

mockServer(() => {
  resetMockNotes();
  resetMockNoteProposals();
});
const get = async (key: string): Promise<Proposal> =>
  (await request(`review/proposals/${key}`)).json() as Promise<Proposal>;
const decide = (key: string, action: string, version: number | null, body: unknown = {}) =>
  request(
    `review/proposals/${key}:${action}`,
    'POST',
    body,
    version === null ? {} : { 'If-Match': `"${String(version)}"` },
  );

describe('Proposals mocks (SV8b)', () => {
  it('lists without a diff and filters by target, kind and state', async () => {
    const page = (await (
      await request('review/proposals?target=N-4&kind=notes.edit&state=pending')
    ).json()) as Page;
    expect(page.items.map((i) => i.key)).toEqual(['PC-12']);
    expect(page.items[0]?.diff ?? null).toBeNull();
    const applied = (await (
      await request('review/proposals?target=N-4&state=applied')
    ).json()) as Page;
    expect(applied.items.map((i) => i.key)).toEqual(['PC-13']);
    const none = (await (await request('review/proposals?target=N-5')).json()) as Page;
    expect(none.items).toEqual([]);
  });

  it('serves the detail with a long_text diff, the version and the ETag', async () => {
    const response = await request('review/proposals/PC-12');
    expect(response.headers.get('ETag')).toBe('"1"');
    const detail = (await response.json()) as Proposal;
    expect(detail).toMatchObject({ key: 'PC-12', version: 1, redacted: false, state: 'pending' });
    expect(detail.diff).toMatchObject({ class: 'long_text', field: 'body' });
  });

  it('requires If-Match equal to the version: 428 without, 412 when it differs', async () => {
    expect((await decide('PC-12', 'approve', null, {})).status).toBe(428);
    const stale = await decide('PC-12', 'approve', 7, {});
    expect(stale.status).toBe(412);
    expect(mockReview.items.get('PC-12')?.state).toBe('pending');
  });

  it('approves: applies the edit, records it against the proposal and moves the version on', async () => {
    const before = mockNotes.edits.length;
    const response = await decide('PC-12', 'approve', 1, { target_version: 1 });
    expect(response.status).toBe(200);
    const body = (await response.json()) as Proposal;
    expect(body).toMatchObject({ state: 'applied', version: 3 });
    expect(mockNotes.edits).toHaveLength(before + 1);
    expect(mockNotes.edits.at(-1)).toMatchObject({ noteKey: 'N-4', proposal: 'PC-12' });
    expect(mockNotes.notes.get('N-4')?.markdown).toContain('(confirmed by Tom)');
  });

  it('answers 409 proposal_stale when the page moved on or when told to', async () => {
    const note = mockNotes.notes.get('N-4');
    if (note) note.version = 5;
    const response = await decide('PC-12', 'approve', 1, { target_version: 1 });
    expect(response.status).toBe(409);
    expect(((await response.json()) as { code: string }).code).toBe('proposal_stale');
    if (note) note.version = 1;
    mockReview.staleNext = true;
    // A stale approval moves the proposal's version on: read it again before each decision.
    const first = (await get('PC-12')).version;
    expect((await decide('PC-12', 'approve', first, { target_version: 1 })).status).toBe(409);
    const second = (await get('PC-12')).version;
    expect((await decide('PC-12', 'approve', second, { target_version: 1 })).status).toBe(200);
  });

  it('rejects with a reason code', async () => {
    expect((await decide('PC-12', 'reject', 1, {})).status).toBe(422);
    const response = await decide('PC-12', 'reject', 1, { reason_code: 'wrong', note: 'No.' });
    expect(response.status).toBe(200);
    expect(await get('PC-12')).toMatchObject({
      state: 'rejected',
      decision: { reason_code: 'wrong', note: 'No.' },
    });
  });

  it('reverts an applied proposal, or answers 409 revert_conflict with the blocks', async () => {
    const detail = await get('PC-13');
    const note = mockNotes.notes.get('N-4');
    mockReview.revertConflict = true;
    const conflict = await decide('PC-13', 'revert', detail.version, {});
    expect(conflict.status).toBe(409);
    const problem = (await conflict.json()) as { code: string; current: { conflicts: unknown[] } };
    expect(problem.code).toBe('revert_conflict');
    expect(problem.current.conflicts).toHaveLength(1);
    expect((await get('PC-13')).state).toBe('applied');
    mockReview.revertConflict = false;
    const ok = await decide('PC-13', 'revert', (await get('PC-13')).version, {});
    expect(ok.status).toBe(200);
    expect((await get('PC-13')).state).toBe('reverted');
    expect(note?.markdown).toContain('adds review queues.');
    expect(mockNotes.edits.find((e) => e.proposal === 'PC-13')?.reverted_at).not.toBeNull();
  });

  it('can fail a detail read and redact it', async () => {
    mockReview.failDetail.set('PC-12', 500);
    expect((await request('review/proposals/PC-12')).status).toBe(500);
    mockReview.failDetail.clear();
    const proposal = mockReview.items.get('PC-12');
    if (proposal) proposal.redacted = true;
    expect(await get('PC-12')).toMatchObject({ redacted: true, diff: null });
  });
});
