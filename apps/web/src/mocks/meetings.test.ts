import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetMockInbox, seedMockMeetingInbox, mockInbox } from './inbox';
import { MOCK_USERS } from './fixtures';
import { FIXTURES, startOf } from './meetings-fixtures';
import { resetMockProjects, seedProjects, setIsolation } from './projects';
import { finishMockProcessing, mockMeetings, resetMockMeetings } from './meetings';
import { gwen, maya, mockServer, request, tom } from './test-helpers';
import { endMockSession, mockState, startMockSession } from './state';
import { resetMockTasks } from './tasks';
import type {
  AcceptAllResult,
  ActionItemRow,
  MeetingDetail,
  MeetingPage,
  RecorderStatus,
  Transcript,
} from './meetings-types';

mockServer(() => {
  // The fixtures are relative to the clock: it stands still at local noon (any zone, any run).
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date(2026, 9, 27, 12, 0));
  resetMockTasks();
  resetMockMeetings();
  resetMockInbox();
});
afterEach(() => {
  endMockSession();
  vi.useRealTimers();
});

const omar = MOCK_USERS[4]?.user.id ?? '';
const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
const as = (id: string): void => {
  startMockSession(id);
};
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });
const detail = (key: string) => get<MeetingDetail>(`meetings/${key}`);
const keys = (page: MeetingPage): string[] => page.items.map((m) => m.key);

describe('the Meetings mock (CC2b G8.3)', () => {
  describe('the list', () => {
    it('lists the past meetings newest first, with the seed meetings among them', async () => {
      const page = await get<MeetingPage>('meetings');
      expect(keys(page)).toEqual(['M-48', 'M-47', 'M-46', 'M-42', 'M-39', 'M-41', 'M-40', 'M-38']);
      expect(page.next_cursor).toBeNull();
      const growth = page.items.find((m) => m.key === 'M-41');
      expect(growth).toMatchObject({
        title: 'Growth sync',
        kind: 'internal',
        platform: 'meet',
        duration_seconds: 42 * 60,
        import: { decision: 'import', status: 'imported' },
        private: false,
      });
      expect(growth?.participants.people.map((p) => p.name)).toContain('Sofia Reyes');
    });

    it('marks the private 1:1 and the skipped meeting with their reasons', async () => {
      const page = await get<MeetingPage>('meetings');
      const oneOnOne = page.items.find((m) => m.key === 'M-42');
      expect(oneOnOne).toMatchObject({
        private: true,
        category: 'one_on_one',
        insights_state: 'waiting_eu_route',
        import: { decision: 'import_private', reason: 'one_on_one' },
      });
      expect(page.items.find((m) => m.key === 'M-39')).toMatchObject({
        import: { decision: 'skip', reason: 'manual_skip' },
        insights_state: 'none',
      });
    });

    it('lists the upcoming calendar meetings, soonest first, for when=upcoming', async () => {
      const page = await get<MeetingPage>('meetings?when=upcoming');
      expect(keys(page)).toEqual(['M-43', 'M-44']);
      expect(page.items[0]).toMatchObject({ started_at: null, duration_seconds: null });
    });

    it('filters by kind, category, platform and participant', async () => {
      expect(keys(await get<MeetingPage>('meetings?kind=external'))).toEqual([
        'M-46',
        'M-39',
        'M-40',
      ]);
      expect(keys(await get<MeetingPage>('meetings?platform=zoom'))).toEqual([
        'M-47',
        'M-46',
        'M-40',
      ]);
      expect(keys(await get<MeetingPage>('meetings?category=company_wide'))).toEqual(['M-38']);
      expect(keys(await get<MeetingPage>('meetings?participant=elena@northwind.example'))).toEqual([
        'M-40',
      ]);
      expect(keys(await get<MeetingPage>('meetings?participant=me&kind=internal'))).toEqual([
        'M-48',
        'M-42',
        'M-41',
        'M-38',
      ]);
    });

    it('pages with a cursor', async () => {
      const first = await get<MeetingPage>('meetings?limit=3');
      expect(keys(first)).toEqual(['M-48', 'M-47', 'M-46']);
      expect(first.next_cursor).not.toBeNull();
      const second = await get<MeetingPage>(`meetings?limit=3&cursor=${first.next_cursor ?? ''}`);
      expect(keys(second)).toEqual(['M-42', 'M-39', 'M-41']);
      const last = await get<MeetingPage>(`meetings?limit=3&cursor=${second.next_cursor ?? ''}`);
      expect(keys(last)).toEqual(['M-40', 'M-38']);
      expect(last.next_cursor).toBeNull();
    });

    it('refuses an unknown filter value and an unknown parameter', async () => {
      expect((await request('meetings?kind=other')).status).toBe(422);
      expect((await request('meetings?colour=red')).status).toBe(422);
      expect((await request('meetings?limit=0')).status).toBe(422);
    });

    it('keeps a private meeting to its participants and everything from a guest', async () => {
      as(omar);
      expect(keys(await get<MeetingPage>('meetings'))).not.toContain('M-42');
      expect((await request('meetings/M-42')).status).toBe(404);
      as(tom);
      expect(keys(await get<MeetingPage>('meetings'))).toContain('M-42');
      as(gwen);
      expect((await get<MeetingPage>('meetings')).items).toEqual([]);
      expect((await request('meetings/M-41')).status).toBe(404);
    });

    it('answers 401 without a session', async () => {
      endMockSession();
      expect((await request('meetings')).status).toBe(401);
    });
  });

  describe('one meeting', () => {
    it('returns the meeting in full with its ETag and the owner capabilities', async () => {
      const response = await request('meetings/M-41');
      expect(response.headers.get('ETag')).toBe('"1"');
      const d = await json<MeetingDetail>(response);
      expect(d).toMatchObject({
        key: 'M-41',
        title: 'Growth sync',
        capabilities: { owner: true, edit: true, regenerate: true, skip: true },
        owner: { name: 'Maya Lind' },
        summary: { source: 'granola' },
      });
      expect(d.chapters.map((c) => c.title)).toEqual([
        'Pricing test',
        'Webinar',
        'Next test: trial length',
        'Recap',
      ]);
      expect(d.decisions.map((x) => x.state)).toEqual(['active', 'active', 'active', 'dismissed']);
      expect(d.people.map((p) => p.name)).toEqual([
        'Maya Lind',
        'Sofia Reyes',
        'Priya Nair',
        'Tom Becker',
      ]);
      expect(d.captures).toHaveLength(2);
      expect(d.topics.map((t) => t.name)).toEqual(['pricing', 'webinar', 'trial length']);
      expect(d.pipeline.map((s) => s.stage)).toEqual([
        'import',
        'insights',
        'topics',
        'links',
        'tasks',
        'search',
      ]);
    });

    it('gives a colleague who is not the owner no edit rights, but the right to skip', async () => {
      as(tom);
      expect((await detail('M-41')).capabilities).toEqual({
        owner: false,
        edit: false,
        regenerate: false,
        skip: true,
        can_decide_crm: false,
      });
      as(omar);
      expect((await detail('M-41')).capabilities.skip).toBe(false);
    });

    it('lists the action items in each state, the ones that are not tasks first', async () => {
      const d = await detail('M-41');
      expect(d.action_items.map((i) => [i.state, i.task_ref])).toEqual([
        ['suggested', 'T-8'],
        ['suggested', 'T-9'],
        ['accepted', 'T-21'],
        ['accepted', 'T-22'],
        ['dismissed', null],
        ['external', null],
      ]);
      expect(d.action_items[0]?.evidence_ms).toBe(390_000);
    });

    it('shows a skipped meeting without content, and a processing and a failed one by state', async () => {
      const skipped = await detail('M-39');
      expect(skipped).toMatchObject({ summary: null, captures: [], insights_state: 'none' });
      expect((await detail('M-47')).insights_state).toBe('running');
      expect(await detail('M-46')).toMatchObject({
        insights_state: 'failed',
        last_run: { status: 'failed', error_code: 'model_unavailable' },
      });
    });

    it('answers 404 for a key that does not exist', async () => {
      expect((await request('meetings/M-999')).status).toBe(404);
    });
  });

  describe('the transcript', () => {
    it('returns the primary capture with speakers and lines', async () => {
      const t = await get<Transcript>('meetings/M-41/transcript');
      expect(t.segments).toHaveLength(11);
      expect(t.segments[0]).toMatchObject({
        seq: 1,
        start_ms: 12_000,
        speaker: 'Maya Lind',
        rule: 'granola_me',
      });
      expect(t.speakers.map((s) => s.display_name)).toEqual([
        'Maya Lind',
        'Sofia Reyes',
        'Tom Becker',
        'Priya Nair',
      ]);
      expect(t.next_from_ms).toBeUndefined();
    });

    it('filters by speaker, by window, and cuts at the limit with next_from_ms', async () => {
      const t = await get<Transcript>('meetings/M-41/transcript');
      const sofia = t.speakers.find((s) => s.display_name === 'Sofia Reyes')?.id ?? '';
      const bySpeaker = await get<Transcript>(`meetings/M-41/transcript?speaker=${sofia}`);
      expect(bySpeaker.segments.map((s) => s.speaker)).toEqual([
        'Sofia Reyes',
        'Sofia Reyes',
        'Sofia Reyes',
      ]);
      const window = await get<Transcript>('meetings/M-41/transcript?from_ms=280000&to_ms=400000');
      expect(window.segments.map((s) => s.start_ms)).toEqual([288_000, 362_000, 390_000]);
      const cut = await get<Transcript>('meetings/M-41/transcript?limit=4');
      expect(cut.segments).toHaveLength(4);
      expect(cut.next_from_ms).toBe(122_000);
      expect(
        (await request('meetings/M-41/transcript?speaker=0198f1c0-0000-7000-8000-000000000000'))
          .status,
      ).toBe(422);
    });

    it('serves the alternative capture and refuses an unknown one', async () => {
      const d = await detail('M-41');
      const other = d.captures.find((c) => !c.primary);
      expect(other).toBeDefined();
      const t = await get<Transcript>(`meetings/M-41/transcript?capture=${other?.id ?? ''}`);
      expect(t.capture_id).toBe(other?.id);
      expect(t.segments).toHaveLength(2);
      expect((await request('meetings/M-41/transcript?capture=nope')).status).toBe(404);
    });

    it('has no transcript for a skipped meeting', async () => {
      expect((await request('meetings/M-39/transcript')).status).toBe(404);
    });
  });

  describe('writes', () => {
    it('edits the summary with If-Match, bumps the version and marks it edited', async () => {
      const response = await request(
        'meetings/M-41/summary',
        'PATCH',
        { markdown: 'Our own text.' },
        match(1),
      );
      expect(response.status).toBe(200);
      expect(response.headers.get('ETag')).toBe('"2"');
      const d = await json<MeetingDetail>(response);
      expect(d.summary).toMatchObject({
        source: 'edited',
        markdown: 'Our own text.',
        edited_by: { name: 'Maya Lind' },
      });
      expect(d.version).toBe(2);
      expect((await detail('M-41')).summary?.markdown).toBe('Our own text.');
    });

    it('answers 412 with the current meeting on a stale If-Match, and changes nothing', async () => {
      await request('meetings/M-41/summary', 'PATCH', { markdown: 'First.' }, match(1));
      const stale = await request(
        'meetings/M-41/summary',
        'PATCH',
        { markdown: 'Second.' },
        match(1),
      );
      expect(stale.status).toBe(412);
      const body = await json<{ code: string; current_version: number }>(stale);
      expect(body).toMatchObject({ code: 'version_conflict', current_version: 2 });
      expect((await detail('M-41')).summary?.markdown).toBe('First.');
    });

    it('refuses an empty summary and a non-owner', async () => {
      expect((await request('meetings/M-41/summary', 'PATCH', { markdown: ' ' })).status).toBe(422);
      as(tom);
      expect((await request('meetings/M-41/summary', 'PATCH', { markdown: 'x' })).status).toBe(403);
    });

    it('edits a suggested action item and refuses an accepted one', async () => {
      const d = await detail('M-41');
      const suggested = d.action_items.find((i) => i.state === 'suggested');
      const accepted = d.action_items.find((i) => i.state === 'accepted');
      const edit = await request(
        `meetings/M-41/action-items/${suggested?.id ?? ''}`,
        'PATCH',
        { text: 'Ask Northwind for a quote', due_date: '2026-11-02', owner_id: maya },
        match(1),
      );
      const after = await json<MeetingDetail>(edit);
      const item = after.action_items.find((i) => i.id === suggested?.id);
      expect(item).toMatchObject({
        text: 'Ask Northwind for a quote',
        due_date: '2026-11-02',
        owner: { name: 'Maya Lind' },
      });
      expect(item?.edited_fields.sort()).toEqual(['due_date', 'owner', 'text']);
      expect(
        (await request(`meetings/M-41/action-items/${accepted?.id ?? ''}`, 'PATCH', { text: 'x' }))
          .status,
      ).toBe(409);
      expect(
        (
          await request(`meetings/M-41/action-items/${suggested?.id ?? ''}`, 'PATCH', {
            owner_id: 'nobody',
          })
        ).status,
      ).toBe(422);
    });

    it('accepts every untouched suggestion as a real task and leaves the edited one', async () => {
      const d = await detail('M-41');
      const edited = d.action_items.find((i) => i.edited_fields.length > 0);
      expect(edited).toBeDefined();
      const response = await request(
        'meetings/M-41/action-items:acceptAll',
        'POST',
        undefined,
        match(1),
      );
      const result = await json<AcceptAllResult>(response);
      expect(result.skipped).toBe(1);
      expect(result.accepted).toHaveLength(1);
      const ref = result.accepted[0]?.task_ref ?? '';
      expect(ref).toMatch(/^T-\d+$/);
      expect((await request(`tasks/${ref}`)).status).toBe(200);
      const after = await detail('M-41');
      expect(after.version).toBe(2);
      expect(after.action_items.find((i) => i.id === result.accepted[0]?.item_id)).toMatchObject({
        state: 'accepted',
        task_ref: ref,
      });
      expect(after.action_items.find((i) => i.id === edited?.id)?.state).toBe('suggested');
    });

    it('edits and dismisses a decision, the dismissed ones going last', async () => {
      const d = await detail('M-41');
      const first = d.decisions[0];
      const edited = await json<MeetingDetail>(
        await request(
          `meetings/M-41/decisions/${first?.id ?? ''}`,
          'PATCH',
          { text: 'Extend to 21 days' },
          match(1),
        ),
      );
      expect(edited.decisions[0]).toMatchObject({ text: 'Extend to 21 days', edited: true });
      const dismissed = await json<MeetingDetail>(
        await request(
          `meetings/M-41/decisions/${first?.id ?? ''}:dismiss`,
          'POST',
          { reason: 'Not a decision' },
          match(2),
        ),
      );
      expect(dismissed.decisions.map((x) => x.state)).toEqual([
        'active',
        'active',
        'dismissed',
        'dismissed',
      ]);
      expect(dismissed.decisions.find((x) => x.id === first?.id)).toMatchObject({
        state: 'dismissed',
        dismiss_reason: 'Not a decision',
      });
    });

    it('renames an anonymous speaker label everywhere, and only that', async () => {
      const t = await get<Transcript>('meetings/M-46/transcript');
      const anonymous = t.speakers.find((s) => s.renamable);
      const named = t.speakers.find((s) => !s.renamable);
      expect(anonymous?.display_name).toBe('Speaker 2');
      const response = await request(
        `meetings/M-46/speakers/${anonymous?.id ?? ''}`,
        'PATCH',
        { display_name: 'Dana Whitfield' },
        match(1),
      );
      expect(response.status).toBe(200);
      const after = await get<Transcript>('meetings/M-46/transcript');
      expect(after.segments.some((s) => s.speaker === 'Dana Whitfield')).toBe(true);
      expect(after.segments.some((s) => s.speaker === 'Speaker 2')).toBe(false);
      expect(
        (await request(`meetings/M-46/speakers/${named?.id ?? ''}`, 'PATCH', { display_name: 'X' }))
          .status,
      ).toBe(409);
    });

    it('skips a meeting (the content is purged) and takes the skip back (it is imported again)', async () => {
      const skipped = await json<MeetingDetail>(
        await request('meetings/M-41:skip', 'POST', { reason: 'manual_skip' }, match(1)),
      );
      expect(skipped).toMatchObject({
        import: { decision: 'skip', reason: 'manual_skip' },
        summary: null,
        action_items: [],
        insights_state: 'none',
        version: 2,
      });
      expect((await request('meetings/M-41/transcript')).status).toBe(404);
      expect((await request('meetings/M-41:skip', 'POST', { reason: 'manual_skip' })).status).toBe(
        409,
      );
      const back = await json<MeetingDetail>(
        await request('meetings/M-41:unskip', 'POST', undefined, match(2)),
      );
      expect(back).toMatchObject({ import: { decision: 'import' }, version: 3 });
      expect(back.summary?.source).toBe('granola');
      expect(back.action_items).toHaveLength(6);
      expect((await request('meetings/M-41/transcript')).status).toBe(200);
    });

    it('lets a colleague skip, but only the person who skipped or the owner take it back', async () => {
      as(tom);
      expect((await request('meetings/M-41:skip', 'POST', { reason: 'objection' })).status).toBe(
        200,
      );
      as(maya);
      expect((await request('meetings/M-41:unskip', 'POST')).status).toBe(200);
      as(tom);
      await request('meetings/M-41:skip', 'POST', { reason: 'objection' });
      as(omar);
      expect((await request('meetings/M-41:unskip', 'POST')).status).toBe(403);
      expect((await request('meetings/M-41:skip', 'POST', { reason: 'objection' })).status).toBe(
        403,
      );
      as(tom);
      expect((await request('meetings/M-41:unskip', 'POST')).status).toBe(200);
      expect((await request('meetings/M-41:unskip', 'POST')).status).toBe(409);
    });

    it('refuses an unknown skip reason', async () => {
      expect((await request('meetings/M-41:skip', 'POST', { reason: 'because' })).status).toBe(422);
    });

    it('retries and regenerates with 202, and finishes processing on demand', async () => {
      const retry = await request('meetings/M-46:retry', 'POST', { stage: 'insights' });
      expect(retry.status).toBe(202);
      expect(await json(retry)).toMatchObject({ started: true, generation: 2 });
      expect((await detail('M-46')).insights_state).toBe('running');
      finishMockProcessing('M-46');
      expect((await detail('M-46')).insights_state).toBe('done');
      expect((await request('meetings/M-46:regenerate', 'POST', {})).status).toBe(202);
      expect((await detail('M-46')).insights_state).toBe('queued');
      expect((await request('meetings/M-46:retry', 'POST', { stage: 'nope' })).status).toBe(422);
    });

    it('does not generate insights for a private or a skipped meeting', async () => {
      expect((await request('meetings/M-42:retry', 'POST', { stage: 'insights' })).status).toBe(
        409,
      );
      expect((await request('meetings/M-39:regenerate', 'POST', {})).status).toBe(409);
      as(tom);
      expect((await request('meetings/M-46:retry', 'POST', { stage: 'insights' })).status).toBe(
        403,
      );
    });

    it('changes the title, category and visibility for the owner only', async () => {
      const response = await request(
        'meetings/M-41',
        'PATCH',
        { title: 'Growth sync (weekly)', category: 'company_wide', visibility: 'private' },
        match(1),
      );
      const d = await json<MeetingDetail>(response);
      expect(d).toMatchObject({
        title: 'Growth sync (weekly)',
        category: 'company_wide',
        category_manual: true,
        private: true,
        insights_state: 'waiting_eu_route',
        import: { decision: 'import_private' },
      });
      const standard = await json<MeetingDetail>(
        await request('meetings/M-41', 'PATCH', { visibility: 'standard' }),
      );
      expect(standard).toMatchObject({ private: false, insights_state: 'done' });
      as(tom);
      expect((await request('meetings/M-41', 'PATCH', { title: 'x' })).status).toBe(403);
      as(maya);
      expect((await request('meetings/M-41', 'PATCH', { category: 'party' })).status).toBe(422);
    });

    it('logs every write with its If-Match and Idempotency-Key, and replays a repeated key', async () => {
      const headers = { ...match(1), 'Idempotency-Key': 'k-1' };
      const first = await request('meetings/M-41/summary', 'PATCH', { markdown: 'Once.' }, headers);
      const second = await request(
        'meetings/M-41/summary',
        'PATCH',
        { markdown: 'Once.' },
        headers,
      );
      expect(second.status).toBe(first.status);
      expect((await detail('M-41')).version).toBe(2);
      expect(mockMeetings.writes[0]).toMatchObject({
        method: 'PATCH',
        path: '/api/v1/meetings/M-41/summary',
        ifMatch: '"1"',
        idempotencyKey: 'k-1',
      });
    });

    it('can be made to fail', async () => {
      mockMeetings.failWrites = { status: 500, times: 1 };
      expect((await request('meetings/M-41/summary', 'PATCH', { markdown: 'x' })).status).toBe(500);
      expect((await request('meetings/M-41/summary', 'PATCH', { markdown: 'x' })).status).toBe(200);
    });
  });

  describe('action items across meetings', () => {
    it('lists those that are not tasks yet first, with the meeting each came from', async () => {
      const page = await get<{ items: ActionItemRow[]; next_cursor: string | null }>(
        'meetings/action-items',
      );
      const firstOther = page.items.findIndex((i) => i.state !== 'suggested');
      expect(firstOther).toBeGreaterThan(0);
      expect(page.items.slice(0, firstOther).every((i) => i.state === 'suggested')).toBe(true);
      expect(page.items.slice(firstOther).every((i) => i.state !== 'suggested')).toBe(true);
      expect(page.items.find((i) => i.text.startsWith('Ask Northwind'))).toMatchObject({
        meeting: 'M-41',
        meeting_title: 'Growth sync',
        owner: { name: 'Tom Becker' },
      });
    });

    it('filters by state, owner, meeting and dates', async () => {
      type Page = { items: ActionItemRow[] };
      const suggested = await get<Page>('meetings/action-items?state=suggested');
      expect(suggested.items.every((i) => i.state === 'suggested')).toBe(true);
      expect(suggested.items.map((i) => i.meeting).sort()).toEqual([
        'M-40',
        'M-41',
        'M-41',
        'M-48',
      ]);
      as(tom);
      const mine = await get<Page>('meetings/action-items?owner=me');
      expect(mine.items.every((i) => i.owner?.name === 'Tom Becker')).toBe(true);
      expect(mine.items.length).toBeGreaterThan(0);
      const one = await get<Page>('meetings/action-items?meeting=M-40');
      expect(one.items.map((i) => i.meeting)).toEqual(['M-40', 'M-40']);
      const none = await get<Page>('meetings/action-items?from=2999-01-01');
      expect(none.items).toEqual([]);
      expect((await request('meetings/action-items?state=weird')).status).toBe(422);
      expect((await request('meetings/action-items?from=yesterday')).status).toBe(422);
    });

    it('leaves out the items of a private meeting for a stranger', async () => {
      as(omar);
      type Page = { items: ActionItemRow[] };
      expect(
        (await get<Page>('meetings/action-items')).items.every((i) => i.meeting !== 'M-42'),
      ).toBe(true);
    });
  });

  describe('the recorder', () => {
    it('reports the connections, the rules and the last 30 days', async () => {
      const r = await get<RecorderStatus>('meetings/recorder');
      expect(r.connections).toEqual([
        { provider: 'granola', status: 'connected' },
        { provider: 'google', status: 'connected' },
      ]);
      expect(r).toMatchObject({ enabled: true, imported_30d: 7, skipped_30d: 1, failed_30d: 1 });
      expect(r.rules.opt_out_action).toBe('private');
    });

    it('reads the rules from the admin settings of the module', async () => {
      const setting = mockState.system.settings.find(
        (s) => s.key === 'meetings.rules.import_hosted_by_others',
      );
      if (!setting) throw new Error('the mock holds no such setting');
      setting.effective = false;
      const r = await get<RecorderStatus>('meetings/recorder');
      setting.effective = true;
      expect(r.rules).toMatchObject({
        import_hosted_by_others: false,
        opt_out_markers: ['[no-record]'],
        opt_out_action: 'private',
      });
    });
  });

  describe('refs, search and the inbox', () => {
    it('resolves M-n refs, and says restricted for a private meeting to a stranger', async () => {
      expect(await get('refs/M-41')).toMatchObject({
        ref: 'M-41',
        title: 'Growth sync',
        state: 'active',
        module: 'meetings',
        url: '/meetings/M-41',
      });
      expect(await get('refs/M-42')).toMatchObject({ chip_state: 'private' });
      as(omar);
      expect(await get('refs/M-42')).toMatchObject({ state: 'restricted', title: null });
      const batch = await get<{ items: { ref: string; title: string | null }[] }>(
        'refs:resolve?refs=M-41,M-40',
      );
      expect(batch.items.map((i) => i.title)).toEqual([
        'Growth sync',
        'Northwind: pilot week 3 check-in',
      ]);
    });

    interface Hit {
      ref: string;
      title: string;
      subtitle: string | null;
      snippet: string | null;
      anchor: string | null;
      highlights: { title: number[][]; snippet: number[][] };
    }
    const search = async (q: string): Promise<Hit[]> => {
      const body = await get<{ groups: { kind: string; items: Hit[] }[] }>(
        `search?q=${q}&kinds=meeting`,
      );
      return body.groups.find((g) => g.kind === 'meeting')?.items ?? [];
    };

    it('finds meetings by title and transcript lines, with the anchor of the real provider', async () => {
      const [byTitle] = await search('growth');
      expect(byTitle).toMatchObject({ ref: 'M-41', title: 'Growth sync', anchor: null });
      expect(byTitle?.highlights.title).toEqual([[0, 6]]);
      const [inLine] = await search('twenty-one');
      expect(inLine).toMatchObject({
        ref: 'M-41',
        title: 'Growth sync',
        subtitle: 'Maya Lind',
        anchor: 'M-41@00:01:40',
      });
      expect(inLine?.snippet).toContain('twenty-one days');
      expect(inLine?.highlights.snippet.length).toBe(1);
    });

    it('finds a chapter with its moment, and nothing in a private meeting for a stranger or a skipped one', async () => {
      expect((await search('next test'))[0]).toMatchObject({
        ref: 'M-41',
        title: 'Next test: trial length',
        subtitle: 'Growth sync',
        anchor: 'M-41@00:12:15',
      });
      expect((await search('workload')).map((h) => h.ref)).toEqual(['M-42']);
      as(omar);
      expect(await search('workload')).toEqual([]);
      as(maya);
      expect(await search('negotiation')).toMatchObject([{ ref: 'M-39', anchor: null }]);
      expect(await search('afford')).toEqual([]);
    });

    it('leaves meetings out of a search that does not ask for them', async () => {
      const body = await get<{ groups: { kind: string }[] }>('search?q=growth&kinds=task');
      expect(body.groups.map((g) => g.kind)).not.toContain('meeting');
    });

    it('raises the recording_failed inbox item of the failed meeting on demand', () => {
      const before = [...(mockInbox.items.get(maya)?.values() ?? [])].length;
      const item = seedMockMeetingInbox();
      expect(item).toMatchObject({
        type_id: 'meetings.recording_failed',
        subject_ref: 'M-46',
        title: 'Insights for [[M-46]] could not be generated',
      });
      expect([...(mockInbox.items.get(maya)?.values() ?? [])]).toHaveLength(before + 1);
    });
  });
});

describe('the fixtures count days like the viewer (CC2b G9.9a)', () => {
  const localDay = (ms: number): string => {
    const d = new Date(ms);
    return `${String(d.getFullYear())}-${String(d.getMonth() + 1)}-${String(d.getDate())}`;
  };

  it('puts every fixture on its local calendar day, whatever the zone and the time of day', () => {
    // Just after local midnight, around noon, and just before the next midnight.
    const clocks = [
      new Date(2026, 9, 28, 0, 20),
      new Date(2026, 9, 28, 12, 0),
      new Date(2026, 9, 28, 23, 40),
    ];
    for (const clock of clocks) {
      for (const fx of FIXTURES) {
        const start = startOf(fx, clock.getTime());
        const wanted = new Date(2026, 9, 28 - fx.daysAgo);
        expect(localDay(start), `M-${String(fx.no)} at ${clock.toString()}`).toBe(
          localDay(wanted.getTime()),
        );
      }
    }
  });
});

describe('sharing a meeting with a project (PJ4S)', () => {
  interface Shares {
    changed: boolean;
    meeting: string;
    version: number;
    shared_projects: { slug: string; name: string }[];
  }
  const idem = (key: string): Record<string, string> => ({ 'Idempotency-Key': key });
  const slugs = (s: Shares): string[] => s.shared_projects.map((p) => p.slug);

  beforeEach(() => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      { slug: 'lumen', name: 'Lumen' },
      { slug: 'quill', name: 'Quill', modules: { meetings: false } },
      { slug: 'orchard', name: 'Orchard', status: 'archived' },
    ]);
    setIsolation(true);
    as(maya);
  });
  afterEach(() => {
    resetMockProjects();
  });

  it('carries the home project and the shares in the detail while projects are on', async () => {
    const d = await detail('M-41');
    expect(d.project).toMatchObject({ slug: 'default', name: 'Default' });
    expect(d.shared_projects?.map((p) => p.name)).toEqual(['Fernhill']);
    setIsolation(false);
    const off = await detail('M-41');
    expect(off.project).toBeUndefined();
    expect(off.shared_projects).toBeUndefined();
  });

  it('shares with a project by slug, once: a repeat changes nothing', async () => {
    const first = await request('meetings/M-41:share', 'POST', { project: 'lumen' }, idem('k1'));
    expect(first.status).toBe(200);
    const body = await json<Shares>(first);
    expect(body).toMatchObject({ changed: true, meeting: 'M-41', version: 2 });
    expect(slugs(body)).toEqual(['fernhill', 'lumen']);
    expect(mockMeetings.writes.at(-1)).toMatchObject({ idempotencyKey: 'k1' });
    const again = await json<Shares>(
      await request('meetings/M-41:share', 'POST', { project: 'lumen' }, idem('k2')),
    );
    expect(again).toMatchObject({ changed: false, version: 2 });
    expect((await detail('M-41')).shared_projects?.map((p) => p.slug)).toEqual([
      'fernhill',
      'lumen',
    ]);
  });

  it('takes a share back, and a repeat changes nothing', async () => {
    await request('meetings/M-41:share', 'POST', { project: 'lumen' });
    const gone = await json<Shares>(
      await request('meetings/M-41:unshare', 'POST', { project: 'lumen' }),
    );
    expect(gone.changed).toBe(true);
    expect(slugs(gone)).toEqual(['fernhill']);
    const again = await json<Shares>(
      await request('meetings/M-41:unshare', 'POST', { project: 'lumen' }),
    );
    expect(again.changed).toBe(false);
  });

  it('refuses a project where Meetings is off, the home project and a restricted meeting', async () => {
    const share = (project: string) => request('meetings/M-41:share', 'POST', { project });
    expect((await share('quill')).status).toBe(409);
    expect((await share('default')).status).toBe(409);
    const record = mockMeetings.records.get('M-41');
    if (record) record.detail.private = true;
    expect((await share('lumen')).status).toBe(409);
  });

  it('lists with the current project: accepted on every read, and a project sees its own and shared meetings', async () => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      { slug: 'fernhill', name: 'Fernhill' },
      { slug: 'lumen', name: 'Lumen' },
    ]);
    setIsolation(true);
    const inDefault = keys(await get<MeetingPage>('meetings?project=default'));
    expect(inDefault).toContain('M-41');
    const inFernhill = keys(await get<MeetingPage>('meetings?project=fernhill'));
    expect(inFernhill).toEqual(['M-41']);
    expect(keys(await get<MeetingPage>('meetings?project=lumen'))).toEqual([]);
    expect((await request('meetings/series?project=default')).status).toBe(200);
    expect((await request('meetings/action-items?project=default')).status).toBe(200);
  });

  it('answers 404 for an archived or unknown project and 403 for a person who cannot edit', async () => {
    const share = (project: string) => request('meetings/M-41:share', 'POST', { project });
    expect((await share('orchard')).status).toBe(404);
    expect((await share('nowhere')).status).toBe(404);
    expect((await request('meetings/M-41:share', 'POST', {})).status).toBe(422);
    as(tom);
    expect((await share('lumen')).status).toBe(403);
  });
});
