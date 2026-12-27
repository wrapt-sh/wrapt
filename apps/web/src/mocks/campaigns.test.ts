import { describe, expect, it } from 'vitest';
import { mockCampaigns, resetMockCampaigns } from './campaigns';
import { setMockCompanyCurrency } from './campaigns-v1-fixtures';
import { recordedMockChanges } from './realtime';
import { endMockSession, startMockSession } from './state';
import { gwen, maya, mockServer, request, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface Person {
  id: string;
  name: string;
}
interface Goal {
  version: number;
  metric_key: string;
  metric_name: string;
  metric_version: number | null;
  target: number;
  reason: string | null;
  set_by: Person;
}
interface CampaignDto {
  verdict?: Record<string, unknown> | null;
  key: string;
  version: number;
  slug: string;
  name: string;
  type: string;
  status: string;
  owner: Person;
  team: Person[];
  start: string;
  end: string | null;
  budget_planned: { amount_minor: number; currency: string } | null;
  spend_total: { amount_minor: number; currency: string } | null;
  channels: string[];
  description: { markdown: string } | null;
  links: { url: string; title: string; kind: string }[];
  launched_at: string | null;
  stopped_at: string | null;
  stop: { reason: string; note: string | null; by: Person } | null;
  paused_note: string | null;
  goal: Goal | null;
  not_trackable_reason: string | null;
  allowed_actions: string[];
}
interface Page {
  items: CampaignDto[];
  next_cursor: string | null;
  total?: number;
}
interface LinkDto {
  code: string;
  url: string;
  utm_source: string;
  utm_medium: string;
  utm_campaign: string;
  utm_content: string;
  archived: boolean;
}
interface SpendEntry {
  id: string;
  date: string;
  amount: { amount_minor: number; currency: string };
  version: number;
  created_by: Person;
  history: { from: { amount?: { amount_minor: number } }; to: object }[];
}
interface SpendDto {
  items: SpendEntry[];
  total: { amount_minor: number; currency: string } | null;
  budget_planned: { amount_minor: number } | null;
  burn: { currency: string; spent_minor: number; planned_minor: number | null } | null;
  other_currency_rows: number;
}
interface TaskRow {
  task_key: string;
  title: string;
  status: string;
  owner: Person | null;
  due_date: string | null;
}
/** The created link is flat: the link's own members and the warning codes. */
type CreatedLinkDto = LinkDto & { warnings: string[] };
interface Problem {
  module_code?: string;
  code: string;
  status: number;
  guard?: string;
  current_version?: number;
  errors?: { pointer: string }[];
}

mockServer(resetMockCampaigns);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `mc-${String((counter += 1))}` });
const post = (path: string, body: unknown = {}, headers: Record<string, string> = {}) =>
  request(path, 'POST', body, { ...key(), ...headers });
const patch = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  request(path, 'PATCH', body, { ...key(), ...headers });
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });
const agent: Record<string, string> = { 'x-mock-principal': 'agent' };
const get = async (k: string) => json<CampaignDto>(await request(`campaigns/${k}`));
const list = async (query = '') => json<Page>(await request(`campaigns${query}`));
const keysOf = (page: Page) => page.items.map((c) => c.key);
const problemOf = async (response: Response) => json<Problem>(response);
const create = async (body: object): Promise<CampaignDto> => {
  const response = await post('campaigns', body);
  expect(response.status).toBe(201);
  return json<CampaignDto>(response);
};

describe('the mockup data', () => {
  it('lists MC-1 to MC-8 with the mockup statuses, types and owners', async () => {
    const page = await list();
    // The default order is the last change first, as the real list answers.
    expect(keysOf(page)).toEqual(['MC-3', 'MC-1', 'MC-7', 'MC-2', 'MC-4', 'MC-6', 'MC-5', 'MC-8']);
    const rows = [...page.items].sort((a, b) =>
      a.key.localeCompare(b.key, 'en', { numeric: true }),
    );
    expect(rows.map((c) => c.status)).toEqual([
      'live',
      'live',
      'live',
      'planned',
      'paused',
      'measuring',
      'stopped',
      'closed',
    ]);
    expect(rows.map((c) => c.type)).toEqual([
      'thought_leadership',
      'paid_ads',
      'webinar',
      'event',
      'outreach',
      'launch',
      'paid_ads',
      'content',
    ]);
    expect(rows[1]?.owner).toMatchObject({ name: 'Sofia Reyes' });
    expect(rows[5]?.owner).toMatchObject({ name: 'Maya Lind' });
    expect(page.next_cursor).toBeNull();
  });

  it('reads one campaign with names, money, goal and no raw owner id as a label', async () => {
    const response = await request('campaigns/MC-2');
    expect(response.headers.get('ETag')).toBe('"1"');
    const c = await json<CampaignDto>(response);
    expect(c).toMatchObject({
      key: 'MC-2',
      name: 'LinkedIn ads: pilot program',
      slug: 'linkedin-pilot-ads',
      budget_planned: { amount_minor: 600000, currency: 'USD' },
      spend_total: { amount_minor: 278000, currency: 'USD' },
      channels: ['LinkedIn'],
      goal: { metric_key: 'MET-7', metric_name: 'Pilot requests', target: 24 },
    });
    expect(c.team.map((p) => p.name)).toEqual(['Sofia Reyes', 'Tom Becker']);
    expect(c.description?.markdown).toContain('Three LinkedIn ad variants');
    expect(c.launched_at).not.toBeNull();
  });

  it('shows no spend as null, never a zero', async () => {
    expect((await get('MC-4')).spend_total).toBeNull();
  });

  it('keeps the stop record of MC-7 and the pause note of MC-5', async () => {
    expect((await get('MC-7')).stop).toMatchObject({
      reason: 'not_performing',
      note: 'CPL 4x target after 3 weeks',
      by: { name: 'Sofia Reyes' },
    });
    expect((await get('MC-5')).paused_note).toContain('Paused Oct 14');
  });

  it('answers 404 for an unknown key and 401 without a session', async () => {
    expect((await request('campaigns/MC-99')).status).toBe(404);
    endMockSession();
    expect((await request('campaigns')).status).toBe(401);
  });

  it('hides campaigns from a guest', async () => {
    startMockSession(gwen);
    expect((await list()).items).toEqual([]);
    expect((await request('campaigns/MC-1')).status).toBe(404);
    expect((await post('campaigns', { name: 'No' })).status).toBe(403);
  });
});

describe('allowed_actions', () => {
  it.each([
    ['MC-1', ['pause', 'stop', 'complete']],
    ['MC-4', ['launch']],
    ['MC-5', ['resume', 'stop']],
    ['MC-6', ['close']],
    ['MC-7', ['measure', 'reopen']],
    ['MC-8', ['correct_verdict']],
  ])('gives the admin %s: %j', async (campaign, actions) => {
    expect((await get(campaign)).allowed_actions).toEqual(actions);
  });

  it('gives a team member the actions, and a reader none (R5)', async () => {
    startMockSession(tom);
    expect((await get('MC-2')).allowed_actions).toEqual(['pause', 'stop', 'complete']);
    expect((await get('MC-1')).allowed_actions).toEqual([]);
    expect((await get('MC-7')).allowed_actions).toEqual([]);
  });

  it('refuses a write from a reader with 403', async () => {
    startMockSession(tom);
    expect((await patch('campaigns/MC-1', { audience: 'x' })).status).toBe(403);
    expect((await post('campaigns/MC-1:pause')).status).toBe(403);
    expect((await post('campaigns/MC-1/spend', {})).status).toBe(403);
  });
});

describe('the list', () => {
  it('pages by cursor with the total on request', async () => {
    const first = await list('?limit=3&include_total=true');
    expect(keysOf(first)).toEqual(['MC-3', 'MC-1', 'MC-7']);
    expect(first.total).toBe(8);
    expect(first.next_cursor).not.toBeNull();
    const second = await list(`?limit=3&cursor=${first.next_cursor ?? ''}`);
    expect(keysOf(second)).toEqual(['MC-2', 'MC-4', 'MC-6']);
    expect(second.total).toBeUndefined();
    const third = await list(`?limit=3&cursor=${second.next_cursor ?? ''}`);
    expect(keysOf(third)).toEqual(['MC-5', 'MC-8']);
    expect(third.next_cursor).toBeNull();
  });

  it('rejects a bad cursor, limit, sort, any group and unknown parameter on the GET', async () => {
    for (const query of [
      '?cursor=zzz',
      '?limit=0',
      '?sort=budget',
      // Not sortable on the backend: the key is the tie-break, status is a grouping, the instant
      // is `updated_at`.
      '?sort=key',
      '?sort=-status',
      '?sort=updated',
      // `GET /campaigns` refuses `group`: grouping is `POST /campaigns:query`.
      '?group=status',
      '?group=type',
      '?group=owner',
      '?color=red',
    ]) {
      const response = await request(`campaigns${query}`);
      expect(response.status).toBe(422);
      expect((await problemOf(response)).code).toBe('invalid_query');
    }
  });

  it.each([
    ['status:live', ['MC-3', 'MC-1', 'MC-2']],
    ['status:live,paused', ['MC-3', 'MC-1', 'MC-2', 'MC-5']],
    ['-status:live', ['MC-7', 'MC-4', 'MC-6', 'MC-5', 'MC-8']],
    ['type:paid_ads', ['MC-7', 'MC-2']],
    ['owner:@me', ['MC-6']],
    ['channels:linkedin', ['MC-3', 'MC-2', 'MC-5']],
    ['channels:"Partner blogs"', ['MC-1']],
    ['reddit', ['MC-7']],
    ['"pilot program"', ['MC-2']],
    ['status:live linkedin', ['MC-2']],
    ['MC-4', ['MC-4']],
    ['type:nope', []],
  ])('filters by %s', async (q, expected) => {
    const page = await list(`?q=${encodeURIComponent(q)}`);
    expect(keysOf(page)).toEqual(expected);
  });

  it('filters by the owner id and the team', async () => {
    const sofia = (await get('MC-1')).owner.id;
    expect(keysOf(await list(`?q=owner:${sofia}`))).toEqual([
      'MC-3',
      'MC-1',
      'MC-7',
      'MC-2',
      'MC-8',
    ]);
    expect(keysOf(await list(`?q=team:${sofia}`))).toContain('MC-4');
  });

  it('rejects an unknown filter field with the valid ones', async () => {
    const response = await request(`campaigns?q=${encodeURIComponent('budget:5')}`);
    expect(response.status).toBe(422);
    expect((await problemOf(response)).code).toBe('invalid_query');
  });

  it('sorts by a field, ascending or descending, and totals follow the filter', async () => {
    expect(keysOf(await list('?sort=-start')).slice(0, 4)).toEqual([
      'MC-4',
      'MC-3',
      'MC-2',
      'MC-5',
    ]);
    expect(keysOf(await list('?sort=name')).slice(0, 2)).toEqual(['MC-4', 'MC-8']);
    expect(keysOf(await list(`?sort=-start&q=${encodeURIComponent('status:live')}`))).toEqual([
      'MC-3',
      'MC-2',
      'MC-1',
    ]);
    expect(keysOf(await list(`?sort=-updated_at&q=${encodeURIComponent('status:live')}`))).toEqual([
      'MC-3',
      'MC-1',
      'MC-2',
    ]);
    const filtered = await list(
      `?q=${encodeURIComponent('status:live')}&include_total=true&limit=1`,
    );
    expect(filtered.total).toBe(3);
  });
});

describe('POST /campaigns:query (CM1 A10)', () => {
  const query = async (body: unknown) => request('campaigns:query', 'POST', body, key());
  interface Groups {
    groups: { key: string; count: number; items: CampaignDto[]; next_cursor: string | null }[];
  }

  it('groups by status with counts and the sort inside each group', async () => {
    const response = await query({
      group_by: { field: 'status' },
      sort: [{ field: 'start', dir: 'desc' }],
    });
    expect(response.status).toBe(200);
    const { groups } = await json<Groups>(response);
    expect(groups.map((g) => [g.key, g.count])).toEqual([
      ['planned', 1],
      ['live', 3],
      ['paused', 1],
      ['stopped', 1],
      ['measuring', 1],
      ['closed', 1],
    ]);
    expect(groups.find((g) => g.key === 'live')?.items.map((c) => c.key)).toEqual([
      'MC-3',
      'MC-2',
      'MC-1',
    ]);
  });

  it('groups by type, applies the structured filter and pages a group by its own cursor', async () => {
    const byType = await json<Groups>(await query({ group_by: { field: 'type' } }));
    expect(byType.groups.flatMap((g) => g.items.map((c) => c.key))).toEqual([
      'MC-1',
      'MC-7',
      'MC-2',
      'MC-3',
      'MC-4',
      'MC-5',
      'MC-8',
      'MC-6',
    ]);
    const filtered = await json<Groups>(
      await query({
        group_by: { field: 'status', per_group_limit: 1 },
        filter: { and: [{ field: 'status', op: 'in', value: ['live', 'paused'] }] },
      }),
    );
    expect(filtered.groups.map((g) => [g.key, g.count, g.items.length])).toEqual([
      ['live', 3, 1],
      ['paused', 1, 1],
    ]);
    expect(filtered.groups[0]?.next_cursor).not.toBeNull();
    expect(filtered.groups[1]?.next_cursor).toBeNull();
  });

  it('answers a flat page without group_by, and refuses unknown members, fields and groups', async () => {
    const flat = await json<Page>(
      await query({ filter: { and: [{ field: 'owner', op: 'eq', value: 'nobody' }] }, limit: 5 }),
    );
    expect(flat.items).toEqual([]);
    for (const body of [
      { group: 'status' },
      { group_by: { field: 'owner' } },
      { sort: [{ field: 'status' }] },
      { sort: [{ field: 'key' }] },
      { filter: { field: 'budget', op: 'eq', value: 1 } },
    ]) {
      const response = await query(body);
      expect(response.status).toBe(422);
      expect((await problemOf(response)).code).toBe('invalid_query');
    }
  });
});

describe('create: dates', () => {
  it('stores an open end as null and refuses an empty or malformed date', async () => {
    const open = await json<CampaignDto & { end: string | null }>(
      await post('campaigns', { name: 'Always on', end: null }),
    );
    expect(open.end).toBeNull();
    for (const body of [{ end: '' }, { end: 'soon' }, { start: '' }, { start: '2026-13' }]) {
      const response = await post('campaigns', { name: 'Bad dates', ...body });
      expect(response.status).toBe(422);
      expect((await problemOf(response)).code).toBe('validation_failed');
    }
  });
});

describe('templates', () => {
  it('has the eleven types with channels, goal suggestion and starter tasks', async () => {
    const templates = await json<
      {
        id: string;
        type: string;
        label: string;
        channels: string[];
        goal_suggestion: { metric_key: string; label: string } | null;
        milestone_tasks: string[];
        built_in: boolean;
        version: number;
        updated_at: string;
        funnel_emphasis: string | null;
      }[]
    >(await request('campaigns/templates'));
    expect(templates).toHaveLength(11);
    expect(templates.map((t) => t.type)).toEqual([
      'thought_leadership',
      'paid_ads',
      'webinar',
      'event',
      'outreach',
      'content',
      'partnership',
      'pr',
      'launch',
      'referral',
      'other',
    ]);
    const ads = templates.find((t) => t.id === 'tpl-paid_ads');
    expect(ads).toMatchObject({
      label: 'Paid ads',
      channels: ['LinkedIn', 'Reddit'],
      goal_suggestion: { metric_key: 'MET-7', label: 'Pilot requests' },
      built_in: true,
      version: 1,
      funnel_emphasis: null,
    });
    expect(ads?.milestone_tasks).toHaveLength(3);
    expect(templates.find((t) => t.type === 'other')?.channels).toEqual([]);
  });
});

describe('create', () => {
  it('creates a draft from a template with the defaults and seeded tasks', async () => {
    const response = await post('campaigns', {
      name: 'Podcast sponsorship',
      type: 'paid_ads',
      template_id: 'tpl-paid_ads',
      seed_tasks: true,
    });
    expect(response.status).toBe(201);
    expect(response.headers.get('Location')).toBe('/api/v1/campaigns/MC-9');
    expect(response.headers.get('ETag')).toBe('"1"');
    const c = await json<CampaignDto>(response);
    expect(c).toMatchObject({
      key: 'MC-9',
      status: 'draft',
      version: 1,
      slug: 'podcast-sponsorship',
      channels: ['LinkedIn', 'Reddit'],
      owner: { name: 'Maya Lind' },
      spend_total: null,
      goal: null,
      allowed_actions: ['plan'],
    });
    expect(c.start < (c.end ?? '')).toBe(true);
    const tasks = await json<TaskRow[]>(await request('campaigns/MC-9/tasks'));
    expect(tasks.map((t) => t.title)).toEqual([
      'Write 4 ad variants',
      'Set up UTM links and conversion tracking',
      'Review cost per lead weekly',
    ]);
    expect(tasks.every((t) => t.status === 'suggested')).toBe(true);
    expect(tasks.map((t) => t.task_key)).toEqual(['T-900', 'T-901', 'T-902']);
  });

  it('keeps the fields that are sent over the template and seeds nothing by default', async () => {
    setMockCompanyCurrency('EUR');
    const c = await create({
      name: 'Own channels',
      template_id: 'tpl-webinar',
      channels: ['Podcast'],
      type: 'webinar',
      start: '2026-12-01',
      end: null,
      budget_planned: { amount_minor: 50000, currency: 'EUR' },
      audience: 'Founders',
    });
    expect(c).toMatchObject({
      channels: ['Podcast'],
      start: '2026-12-01',
      end: null,
      budget_planned: { amount_minor: 50000, currency: 'EUR' },
    });
    expect(await json<TaskRow[]>(await request(`campaigns/${c.key}/tasks`))).toEqual([]);
  });

  it('derives a unique slug and answers a taken or invalid one', async () => {
    expect((await create({ name: 'Same name' })).slug).toBe('same-name');
    expect((await create({ name: 'Same name' })).slug).toBe('same-name-2');
    const taken = await post('campaigns', { name: 'X campaign', slug: 'reddit-ads-test' });
    expect(taken.status).toBe(409);
    expect((await problemOf(taken)).module_code).toBe('campaigns.slug_taken');
    const bad = await post('campaigns', { name: 'X campaign', slug: 'AB' });
    expect(bad.status).toBe(422);
  });

  it('needs a name, a known type and owner, and refuses unknown fields', async () => {
    const noName = await post('campaigns', { name: '  ' });
    expect(noName.status).toBe(422);
    expect((await problemOf(noName)).errors?.[0]?.pointer).toBe('/name');
    expect((await post('campaigns', { name: 'A', type: 'nope' })).status).toBe(422);
    const owner = await post('campaigns', { name: 'A', owner: 'u-nobody' });
    expect((await problemOf(owner)).module_code).toBe('campaigns.unknown_person');
    expect((await post('campaigns', { name: 'A', color: 'red' })).status).toBe(422);
  });

  it('accepts a goal and links in the body and checks the metric', async () => {
    const c = await create({
      name: 'With goal',
      goal: { metric_key: 'MET-9', target: 12, due_date: '2026-12-12' },
      links: [
        {
          destination_url: 'https://acme.example/demo',
          utm_source: 'meetup',
          utm_medium: 'event',
          placement: 'page',
        },
      ],
    });
    expect(c.goal).toMatchObject({ metric_key: 'MET-9', target: 12, version: 1 });
    const links = await json<LinkDto[]>(await request(`campaigns/${c.key}/links`));
    expect(links).toHaveLength(1);
    const bad = await post('campaigns', {
      name: 'Bad metric',
      goal: { metric_key: 'MET-99', target: 1, due_date: '2026-12-12' },
    });
    expect((await problemOf(bad)).module_code).toBe('campaigns.unknown_metric');
  });

  it('answers an agent that sends a commitment in the create body with 422', async () => {
    const response = await post('campaigns', { name: 'Agent draft', seed_tasks: true }, agent);
    expect(response.status).toBe(422);
    expect((await problemOf(response)).module_code).toBe('campaigns.commitment_in_create');
    expect((await post('campaigns', { name: 'Agent draft' }, agent)).status).toBe(201);
  });

  it('lists the new campaign and announces it on the realtime topics', async () => {
    await create({ name: 'Announced' });
    expect(keysOf(await list()).at(0)).toBe('MC-9');
    const change = recordedMockChanges().find((c) => c.frame['ref'] === 'MC-9');
    expect(change?.topics).toEqual(['collection:campaigns', 'entity:MC-9']);
    expect(change?.frame['op']).toBe('created');
  });
});

describe('patch', () => {
  it('merges fields, bumps the version and honours If-Match', async () => {
    const response = await patch('campaigns/MC-2', { audience: 'CTOs', end: null }, match(1));
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toBe('"2"');
    expect(await json<CampaignDto>(response)).toMatchObject({ version: 2, end: null });
    const stale = await patch('campaigns/MC-2', { audience: 'VPs' }, match(1));
    expect(stale.status).toBe(412);
    expect(await problemOf(stale)).toMatchObject({ code: 'version_conflict', current_version: 2 });
  });

  it('saves the description as the editor document and clears it with null', async () => {
    const saved = await json<CampaignDto>(
      await patch('campaigns/MC-4', { description: { markdown: 'New plan' } }),
    );
    expect(saved.description).toEqual({ markdown: 'New plan' });
    expect(
      (await json<CampaignDto>(await patch('campaigns/MC-4', { description: null }))).description,
    ).toBeNull();
  });

  it('changes the type only in draft and the owner to a known person', async () => {
    expect((await patch('campaigns/MC-2', { type: 'webinar' })).status).toBe(422);
    const draft = await create({ name: 'Typed', type: 'other' });
    expect(
      (await json<CampaignDto>(await patch(`campaigns/${draft.key}`, { type: 'event' }))).type,
    ).toBe('event');
    const unknown = await patch('campaigns/MC-4', { owner: 'u-nobody' });
    expect((await problemOf(unknown)).module_code).toBe('campaigns.unknown_person');
  });

  it('locks the slug once the campaign has started or has a link, and refuses a taken one', async () => {
    const live = await patch('campaigns/MC-2', { slug: 'new-slug' });
    expect(live.status).toBe(409);
    expect((await problemOf(live)).module_code).toBe('campaigns.slug_locked');
    const draft = await create({ name: 'Slugged' });
    const taken = await patch(`campaigns/${draft.key}`, { slug: 'reddit-ads-test' });
    expect((await problemOf(taken)).module_code).toBe('campaigns.slug_taken');
    expect(
      (await json<CampaignDto>(await patch(`campaigns/${draft.key}`, { slug: 'fresh-slug' }))).slug,
    ).toBe('fresh-slug');
    await post(`campaigns/${draft.key}/links`, {
      destination_url: 'https://acme.example/x',
      utm_source: 'a',
      utm_medium: 'b',
    });
    const afterLink = await patch(`campaigns/${draft.key}`, { slug: 'other-slug' });
    expect((await problemOf(afterLink)).module_code).toBe('campaigns.slug_locked');
    // The same slug again is not a change.
    expect((await patch(`campaigns/${draft.key}`, { slug: 'fresh-slug' })).status).toBe(200);
  });

  it('keeps the closed campaign read-only for every write', async () => {
    const calls = [
      patch('campaigns/MC-8', { audience: 'x' }),
      post('campaigns/MC-8/goals', {
        metric_key: 'MET-3',
        target: 1,
        due_date: '2026-12-01',
        reason: 'r',
      }),
      post('campaigns/MC-8/links', {
        destination_url: 'https://acme.example',
        utm_source: 'a',
        utm_medium: 'b',
      }),
      post('campaigns/MC-8/spend', {
        date: '2026-10-01',
        amount: { amount_minor: 100, currency: 'USD' },
      }),
      post('campaigns/MC-8/tasks', { title: 'A task' }),
      post('campaigns/MC-8:reopen', { reason: 'why' }),
      post('campaigns/MC-8:pause'),
    ];
    for (const response of await Promise.all(calls)) {
      expect(response.status).toBe(409);
      expect((await problemOf(response)).module_code).toBe('campaigns.closed');
    }
  });

  it('corrects the verdict of a closed campaign through :correctVerdict, with a reason', async () => {
    const noReason = await post('campaigns/MC-8:correctVerdict', { learn: 'Better' });
    expect(noReason.status).toBe(422);
    const response = await post('campaigns/MC-8:correctVerdict', {
      learn: 'The first count was wrong, so the learning changes',
      reason: 'The first count was wrong',
    });
    expect(response.status).toBe(200);
    expect((await get('MC-8')).verdict).toMatchObject({
      learn: 'The first count was wrong, so the learning changes',
      corrections: [{ reason: 'The first count was wrong' }],
    });
    const open = await post('campaigns/MC-4:correctVerdict', { reason: 'x' });
    expect(open.status).toBe(409);
    expect((await problemOf(open)).module_code).toBe('campaigns.invalid_transition');
  });

  it('holds an agent budget change as a proposal and applies a descriptive edit directly', async () => {
    const held = await patch(
      'campaigns/MC-1',
      { budget_planned: { amount_minor: 1, currency: 'USD' } },
      agent,
    );
    expect(held.status).toBe(202);
    const body = await json<{ proposal: string; status: string; review_url: string }>(held);
    expect(body).toMatchObject({
      proposal: expect.stringMatching(/^PC-\d+$/) as string,
      status: 'proposed',
    });
    expect(body.review_url).toContain(body.proposal);
    expect((await get('MC-1')).budget_planned?.amount_minor).toBe(150000);
    const direct = await patch('campaigns/MC-1', { audience: 'Leads' }, agent);
    expect(direct.status).toBe(200);
  });
});

describe('the lifecycle', () => {
  it('walks a draft to stopped and measuring with its guards, and refuses the invalid', async () => {
    const draft = await create({ name: 'Quiet test', type: 'other' });
    const k = draft.key;
    const guard = async (path: string, body: unknown = {}) => {
      const response = await post(path, body);
      expect(response.status).toBe(409);
      const p = await problemOf(response);
      expect(p.code).toBe('conflict');
      expect(p.module_code).toBe('campaigns.guard_failed');
      return p.guard;
    };
    expect(await guard(`campaigns/${k}:plan`)).toBe('channels');
    await patch(`campaigns/${k}`, { channels: ['Blog'] });
    const planned = await json<CampaignDto>(await post(`campaigns/${k}:plan`));
    expect(planned).toMatchObject({ status: 'planned', allowed_actions: ['launch'] });

    expect(await guard(`campaigns/${k}:launch`)).toBe('goal');
    const goal = await post(`campaigns/${k}/goals`, {
      metric_key: 'MET-4',
      target: 10,
      due_date: '2026-12-01',
    });
    expect(goal.status).toBe(201);
    expect(await guard(`campaigns/${k}:launch`)).toBe('tracking');
    await patch(`campaigns/${k}`, { not_trackable_reason: 'Brand awareness, not trackable' });
    const live = await json<CampaignDto>(await post(`campaigns/${k}:launch`));
    expect(live.status).toBe('live');
    expect(live.launched_at).not.toBeNull();
    expect(live.allowed_actions).toEqual(['pause', 'stop', 'complete']);

    const paused = await json<CampaignDto>(await post(`campaigns/${k}:pause`, { note: 'Waiting' }));
    expect(paused).toMatchObject({ status: 'paused', paused_note: 'Waiting' });
    const resumed = await json<CampaignDto>(await post(`campaigns/${k}:resume`));
    expect(resumed).toMatchObject({ status: 'live', paused_note: null });

    expect(await guard(`campaigns/${k}:stop`, {})).toBe('reason');
    const stopped = await json<CampaignDto>(
      await post(`campaigns/${k}:stop`, {
        reason: 'budget',
        note: 'Out of money',
        open_tasks: 'keep',
      }),
    );
    expect(stopped).toMatchObject({
      status: 'stopped',
      stop: { reason: 'budget', note: 'Out of money', by: { name: 'Maya Lind' } },
    });
    expect(stopped.stopped_at).not.toBeNull();

    const again = await post(`campaigns/${k}:stop`, { reason: 'budget', open_tasks: 'keep' });
    expect(again.status).toBe(200);
    expect((await json<CampaignDto>(again)).version).toBe(stopped.version);

    const back = await post(`campaigns/${k}:resume`);
    expect(back.status).toBe(409);
    expect((await problemOf(back)).module_code).toBe('campaigns.invalid_transition');

    const measuring = await json<CampaignDto>(await post(`campaigns/${k}:measure`));
    expect(measuring.status).toBe('measuring');
  });

  it('completes a live campaign and measures it', async () => {
    expect((await json<CampaignDto>(await post('campaigns/MC-1:complete'))).status).toBe(
      'completed',
    );
    expect((await json<CampaignDto>(await post('campaigns/MC-1:measure'))).status).toBe(
      'measuring',
    );
  });

  it('treats an action that repeats the current state as a no-op, not an error', async () => {
    const before = await get('MC-1');
    const response = await post('campaigns/MC-1:launch');
    expect(response.status).toBe(200);
    expect((await json<CampaignDto>(response)).version).toBe(before.version);
  });

  it('refuses every action that does not fit the status', async () => {
    for (const [campaign, action] of [
      ['MC-1', 'plan'],
      ['MC-5', 'launch'],
      ['MC-4', 'resume'],
      ['MC-4', 'pause'],
      ['MC-4', 'stop'],
      ['MC-6', 'complete'],
      ['MC-5', 'measure'],
      ['MC-5', 'reopen'],
    ] as const) {
      const response = await post(`campaigns/${campaign}:${action}`, { reason: 'x' });
      expect(response.status).toBe(409);
      expect((await problemOf(response)).module_code).toBe('campaigns.invalid_transition');
    }
  });

  it('checks If-Match on an action', async () => {
    const stale = await post('campaigns/MC-1:pause', {}, match(5));
    expect(stale.status).toBe(412);
    expect((await post('campaigns/MC-1:pause', {}, match(1))).status).toBe(200);
  });

  it('cancels the open tasks when asked, and keeps them otherwise', async () => {
    await post('campaigns/MC-1:stop', { reason: 'out_of_capacity', open_tasks: 'cancel' });
    const tasks = await json<TaskRow[]>(await request('campaigns/MC-1/tasks'));
    expect(tasks.map((t) => [t.task_key, t.status])).toEqual([
      ['T-190', 'done'],
      ['T-191', 'canceled'],
      ['T-192', 'canceled'],
    ]);
    await post('campaigns/MC-2:stop', { reason: 'budget', open_tasks: 'keep' });
    const kept = await json<TaskRow[]>(await request('campaigns/MC-2/tasks'));
    expect(kept.map((t) => t.status)).toEqual(['done', 'doing', 'todo']);
  });

  it('lets only an admin reopen a stopped campaign, with a reason', async () => {
    startMockSession(tom);
    const notAdmin = await post('campaigns/MC-7:reopen', { reason: 'Mistake' });
    expect(notAdmin.status).toBe(403);
    expect((await problemOf(notAdmin)).module_code).toBe('campaigns.not_admin');
    startMockSession(maya);
    const noReason = await post('campaigns/MC-7:reopen', {});
    expect((await problemOf(noReason)).guard).toBe('reason');
    const reopened = await json<CampaignDto>(
      await post('campaigns/MC-7:reopen', { reason: 'Mistake' }),
    );
    expect(reopened).toMatchObject({ status: 'live', stop: null, stopped_at: null });
  });

  it('lets only the owner or an admin measure', async () => {
    startMockSession(tom);
    expect(
      (await post('campaigns/MC-2:stop', { reason: 'budget', open_tasks: 'keep' })).status,
    ).toBe(200);
    expect((await post('campaigns/MC-2:measure')).status).toBe(403);
  });

  it('holds every agent lifecycle action as a proposal and changes nothing', async () => {
    const response = await post('campaigns/MC-4:launch', {}, agent);
    expect(response.status).toBe(202);
    expect(await json<{ status: string }>(response)).toMatchObject({ status: 'proposed' });
    expect((await get('MC-4')).status).toBe('planned');
    expect(
      (await post('campaigns/MC-1:stop', { reason: 'budget', open_tasks: 'keep' }, agent)).status,
    ).toBe(202);
    expect((await get('MC-1')).status).toBe('live');
  });

  it('announces a lifecycle change on the realtime topics', async () => {
    await post('campaigns/MC-1:pause');
    const change = recordedMockChanges().find(
      (c) => c.frame['event_type'] === 'campaigns.campaign.paused',
    );
    expect(change?.topics).toEqual(['collection:campaigns', 'entity:MC-1']);
    expect(change?.frame['version']).toBe(2);
  });
});

describe('goals', () => {
  it('lists the history newest first', async () => {
    const goals = await json<Goal[]>(await request('campaigns/MC-3/goals'));
    expect(goals.map((g) => [g.version, g.target])).toEqual([
      [2, 300],
      [1, 250],
    ]);
    expect(goals[0]?.set_by.name).toBe('Sofia Reyes');
    expect(goals[0]?.reason).toBe('Replaced after the speaker network confirmed more reach');
  });

  it('needs a reason once the campaign has left draft and planned', async () => {
    const body = { metric_key: 'MET-12', target: 350, due_date: '2026-11-05' };
    const refused = await post('campaigns/MC-3/goals', body);
    expect(refused.status).toBe(422);
    expect((await problemOf(refused)).module_code).toBe('campaigns.goal_reason_required');
    const saved = await post('campaigns/MC-3/goals', { ...body, reason: 'Speakers added' });
    expect(saved.status).toBe(201);
    expect(await json<Goal>(saved)).toMatchObject({
      version: 3,
      target: 350,
      reason: 'Speakers added',
      metric_version: 1,
    });
    expect((await get('MC-3')).goal).toMatchObject({ version: 3, target: 350 });
    const goals = await json<Goal[]>(await request('campaigns/MC-3/goals'));
    expect(goals.map((g) => g.version)).toEqual([3, 2, 1]);
  });

  it('changes a goal in planned without a reason and rejects an unknown metric', async () => {
    const saved = await post('campaigns/MC-4/goals', {
      metric_key: 'MET-9',
      target: 15,
      due_date: '2026-12-12',
    });
    expect(saved.status).toBe(201);
    expect((await json<Goal>(saved)).version).toBe(2);
    const unknown = await post('campaigns/MC-4/goals', {
      metric_key: 'MET-99',
      target: 1,
      due_date: '2026-12-12',
    });
    expect((await problemOf(unknown)).module_code).toBe('campaigns.unknown_metric');
  });

  it('holds an agent goal as a proposal', async () => {
    const response = await post(
      'campaigns/MC-4/goals',
      { metric_key: 'MET-9', target: 20, due_date: '2026-12-12' },
      agent,
    );
    expect(response.status).toBe(202);
    expect((await get('MC-4')).goal?.target).toBe(12);
  });
});

describe('tracked links and the UTM builder', () => {
  const link = {
    destination_url: 'https://acme.example/berlin?utm_source=old&ref=x',
    utm_source: 'LinkedIn',
    utm_medium: 'Paid',
    placement: 'ad-d',
  };

  it('lists the fixture links with the code as utm_content', async () => {
    const links = await json<LinkDto[]>(await request('campaigns/MC-2/links'));
    expect(links.map((l) => l.code)).toEqual(['li-a', 'li-b', 'li-c']);
    for (const l of links) {
      expect(l.utm_content).toBe(l.code);
      expect(l.utm_campaign).toBe('linkedin-pilot-ads');
      expect(new URL(l.url).searchParams.get('utm_content')).toBe(l.code);
    }
  });

  it('creates a link with a generated code, read-only utm_content, replaced UTM and no warnings', async () => {
    const response = await post('campaigns/MC-4/links', { ...link, utm_content: 'hack' });
    expect(response.status).toBe(201);
    const answer = await json<CreatedLinkDto>(response);
    const created = answer;
    expect(created.code).toBe('mc-4-ad-d');
    expect(created.utm_content).toBe('mc-4-ad-d');
    expect(answer.warnings).toEqual([]);
    const url = new URL(created.url);
    expect(Object.fromEntries(url.searchParams)).toEqual({
      utm_source: 'linkedin',
      utm_medium: 'paid',
      utm_campaign: 'berlin-meetup-agents-night',
      utm_content: 'mc-4-ad-d',
      ref: 'x',
    });
    expect(url.origin + url.pathname).toBe('https://acme.example/berlin');
  });

  it('refuses a host outside the allow list and a destination that is not http(s)', async () => {
    const other = await post('campaigns/MC-4/links', {
      ...link,
      destination_url: 'https://other.example/x',
    });
    expect(other.status).toBe(422);
    expect((await problemOf(other)).errors?.[0]?.pointer).toBe('/destination_url');
    const plain = await json<CreatedLinkDto>(
      await post('campaigns/MC-4/links', { ...link, destination_url: 'http://acme.example/x' }),
    );
    expect(plain.warnings).toEqual([]);
    const ftp = await post('campaigns/MC-4/links', {
      ...link,
      destination_url: 'ftp://acme.example/x',
    });
    expect(ftp.status).toBe(422);
  });

  it('gives a repeated placement a numbered code and refuses a taken code', async () => {
    await post('campaigns/MC-4/links', link);
    const second = await json<CreatedLinkDto>(await post('campaigns/MC-4/links', link));
    expect(second.code).toBe('mc-4-ad-d-2');
    const taken = await post('campaigns/MC-4/links', { ...link, code: 'be-mu' });
    expect(taken.status).toBe(409);
    expect((await problemOf(taken)).module_code).toBe('campaigns.link_code_taken');
  });

  it('archives a link and keeps it in the list', async () => {
    const response = await post('campaigns/MC-4/links/be-mu:archive');
    expect(response.status).toBe(200);
    expect((await json<LinkDto>(response)).archived).toBe(true);
    const links = await json<LinkDto[]>(await request('campaigns/MC-4/links'));
    expect(links.find((l) => l.code === 'be-mu')?.archived).toBe(true);
    expect((await post('campaigns/MC-4/links/nope:archive')).status).toBe(404);
  });

  it('counts an archived link out of the launch guard', async () => {
    const draft = await create({
      name: 'Tracked',
      type: 'content',
      channels: ['Blog'],
      goal: { metric_key: 'MET-3', target: 5, due_date: '2026-12-01' },
    });
    await post(`campaigns/${draft.key}:plan`);
    const made = await json<CreatedLinkDto>(
      await post(`campaigns/${draft.key}/links`, {
        destination_url: 'https://acme.example/blog',
        utm_source: 'blog',
        utm_medium: 'owned',
      }),
    );
    await post(`campaigns/${draft.key}/links/${made.code}:archive`);
    const response = await post(`campaigns/${draft.key}:launch`);
    expect((await problemOf(response)).guard).toBe('tracking');
  });

  it('builds a URL without a campaign: lower case, params, existing query kept', async () => {
    const response = await post('campaigns:utm', {
      destination_url: 'https://acme.example/a?x=1',
      slug: 'pilot',
      source: 'LinkedIn',
      medium: 'paid',
      content: 'v1',
      term: 'agents',
    });
    expect(response.status).toBe(200);
    const result = await json<{ url: string; params: Record<string, string> }>(response);
    expect(result.params).toEqual({
      x: '1',
      utm_source: 'linkedin',
      utm_medium: 'paid',
      utm_campaign: 'pilot',
      utm_content: 'v1',
      utm_term: 'agents',
    });
    expect(result.url).toContain('utm_campaign=pilot');
    expect(
      (await post('campaigns:utm', { destination_url: 'nope', source: 'a', medium: 'b' })).status,
    ).toBe(422);
    expect(
      (await post('campaigns:utm', { destination_url: 'https://acme.example', medium: 'b' }))
        .status,
    ).toBe(422);
  });
});

describe('spend', () => {
  const amount = (amount_minor: number, currency = 'USD') => ({ amount_minor, currency });
  const spend = async (k: string) => json<SpendDto>(await request(`campaigns/${k}/spend`));

  it('lists entries newest first with the total, the budget and the burn', async () => {
    const s = await spend('MC-2');
    expect(s.items.map((e) => e.date)).toEqual(['2026-10-19', '2026-10-15', '2026-10-08']);
    expect(s.total).toEqual(amount(278000));
    expect(s.budget_planned).toMatchObject({ amount_minor: 600000 });
    expect(s.burn).toEqual({ currency: 'USD', spent_minor: 278000, planned_minor: 600000 });
    expect(s.other_currency_rows).toBe(0);
  });

  it('answers no entries as an empty list and nulls, never a zero total', async () => {
    const s = await spend('MC-4');
    expect(s).toMatchObject({ items: [], total: null, burn: null, other_currency_rows: 0 });
    expect(s.budget_planned).not.toBeNull();
  });

  it('adds an entry in another currency, counts it aside and bumps the campaign version', async () => {
    // CM7a: writes must be in the company currency, so the company is on EUR here.
    setMockCompanyCurrency('EUR');
    const response = await post('campaigns/MC-2/spend', {
      date: '2026-10-21',
      amount: amount(12500, 'EUR'),
      channel: 'LinkedIn',
      note: 'Agency fee',
    });
    expect(response.status).toBe(201);
    const entry = await json<SpendEntry>(response);
    expect(entry).toMatchObject({ version: 1, created_by: { name: 'Maya Lind' }, history: [] });
    const s = await spend('MC-2');
    expect(s.total).toEqual(amount(278000));
    expect(s.burn).toEqual({ currency: 'USD', spent_minor: 278000, planned_minor: 600000 });
    expect(s.other_currency_rows).toBe(1);
    const campaign = await get('MC-2');
    expect(campaign.version).toBe(2);
    expect(campaign.spend_total).toEqual(amount(278000));
  });

  it('edits an entry and appends to its history, honouring If-Match', async () => {
    const entry = (await spend('MC-2')).items[0] as SpendEntry;
    const edited = await patch(
      `campaigns/MC-2/spend/${entry.id}`,
      { amount: amount(95000), note: 'Corrected' },
      match(1),
    );
    expect(edited.status).toBe(200);
    const after = await json<SpendEntry>(edited);
    expect(after).toMatchObject({ version: 2, amount: amount(95000) });
    expect(after.history).toHaveLength(1);
    expect(after.history[0]?.from.amount?.amount_minor).toBe(90000);
    const stale = await patch(`campaigns/MC-2/spend/${entry.id}`, { note: 'Again' }, match(1));
    expect(stale.status).toBe(412);
    expect((await spend('MC-2')).total).toEqual(amount(283000));
  });

  it('deletes an entry and drops the total back', async () => {
    const entry = (await spend('MC-2')).items[0] as SpendEntry;
    expect(
      (await request(`campaigns/MC-2/spend/${entry.id}`, 'DELETE', undefined, key())).status,
    ).toBe(204);
    expect((await spend('MC-2')).total).toEqual(amount(188000));
    expect(
      (await request(`campaigns/MC-2/spend/${entry.id}`, 'DELETE', undefined, key())).status,
    ).toBe(404);
  });

  it('rejects a missing date and a zero amount with the field pointer', async () => {
    const date = await post('campaigns/MC-2/spend', { amount: amount(100) });
    expect((await problemOf(date)).errors?.[0]?.pointer).toBe('/date');
    const zero = await post('campaigns/MC-2/spend', { date: '2026-10-21', amount: amount(0) });
    expect((await problemOf(zero)).errors?.[0]?.pointer).toBe('/amount');
  });

  it('refuses an agent spend write', async () => {
    const response = await post(
      'campaigns/MC-2/spend',
      { date: '2026-10-21', amount: amount(100) },
      agent,
    );
    expect(response.status).toBe(403);
    expect((await problemOf(response)).module_code).toBe('campaigns.agent_unsupported');
  });
});

describe('the task index', () => {
  it('lists the rows with the owner by name and the due date', async () => {
    const tasks = await json<TaskRow[]>(await request('campaigns/MC-2/tasks'));
    expect(tasks[0]).toMatchObject({
      task_key: 'T-184',
      title: 'Write 4 ad variants',
      status: 'done',
      owner: { name: 'Sofia Reyes' },
      due_date: '2026-10-05',
    });
  });

  it('adds a suggested task by default, or a todo directly, and announces it', async () => {
    const response = await post('campaigns/MC-4/tasks', {
      title: 'Order stickers',
      due_date: '2026-11-01',
      mode: 'suggest',
    });
    expect(response.status).toBe(201);
    expect(await json<{ task_key: string }>(response)).toEqual({ task_key: 'T-900' });
    await post('campaigns/MC-4/tasks', {
      title: 'Book the speaker',
      mode: 'create',
      assignee_id: tomId(),
    });
    const tasks = await json<TaskRow[]>(await request('campaigns/MC-4/tasks'));
    expect(tasks.at(-2)).toMatchObject({
      title: 'Order stickers',
      status: 'suggested',
      owner: null,
    });
    expect(tasks.at(-1)).toMatchObject({
      title: 'Book the speaker',
      status: 'todo',
      owner: { name: 'Tom Becker' },
    });
    expect(recordedMockChanges().some((c) => c.topics.includes('collection:tasks'))).toBe(true);
  });

  it('needs a title and a known assignee', async () => {
    expect((await post('campaigns/MC-4/tasks', { title: ' ' })).status).toBe(422);
    const unknown = await post('campaigns/MC-4/tasks', {
      title: 'A task',
      assignee_id: 'u-nobody',
    });
    expect((await problemOf(unknown)).module_code).toBe('campaigns.unknown_person');
  });
});

describe('accepting a suggested task of an index', () => {
  it('moves it to todo, announces it, and refuses a task that is not suggested', async () => {
    await post('campaigns/MC-4/tasks', { title: 'Order stickers', mode: 'suggest' });
    const accepted = await post('tasks/T-900:accept', { status: 'todo' });
    expect(accepted.status).toBe(200);
    const tasks = await json<TaskRow[]>(await request('campaigns/MC-4/tasks'));
    expect(tasks.find((t) => t.task_key === 'T-900')?.status).toBe('todo');
    expect(recordedMockChanges().some((c) => c.topics.includes('entity:T-900'))).toBe(true);
    const again = await post('tasks/T-900:accept', { status: 'todo' });
    expect(again.status).toBe(409);
  });
});

describe('refs', () => {
  it('resolves MC-n for the resolver, with the status as the chip state', async () => {
    const answer = await json<{
      ref: string;
      state: string;
      module: string;
      entity_type: string;
      title: string;
      chip_state: string;
      url: string;
    }>(await request('refs/MC-2'));
    expect(answer).toMatchObject({
      ref: 'MC-2',
      state: 'active',
      module: 'campaigns',
      entity_type: 'campaign',
      title: 'LinkedIn ads: pilot program',
      chip_state: 'live',
      url: '/campaigns/MC-2',
    });
  });

  it('resolves a campaign created in the session and follows its status', async () => {
    const draft = await create({ name: 'Fresh one' });
    const one = await json<{ title: string; chip_state: string }>(
      await request(`refs/${draft.key}`),
    );
    expect(one).toMatchObject({ title: 'Fresh one', chip_state: 'draft' });
    const batch = await json<{ items: { ref: string; state: string }[] }>(
      await request(`refs:resolve?refs=${draft.key},MC-1`),
    );
    expect(batch.items.map((i) => [i.ref, i.state])).toEqual([
      [draft.key, 'active'],
      ['MC-1', 'active'],
    ]);
  });
});

interface PartnerDto {
  id: string;
  version: number;
  campaign_key: string;
  person: { key: string | null; name: string };
  company: { key: string; name: string } | null;
  outlet: string;
  outlet_url: string | null;
  stage: string;
  stage_since: string;
  access: {
    kind: string;
    granted_at: string;
    expires_at: string | null;
    length_days: number | null;
  } | null;
  access_proposal: unknown;
  deliverables: {
    id: string;
    kind: string;
    title: string;
    status: string;
    url: string | null;
    published_on: string | null;
  }[];
  reach: { audience: number; as_of: string; source: string } | null;
  fee: { amount_minor: number; currency: string } | null;
  value_given: { amount_minor: number; currency: string } | null;
  cost: { amount_minor: number; currency: string }[];
  link: { code: string; url: string } | null;
  traffic: { visits: number | null; signups: number | null; data_through: string | null } | null;
  leads: number;
  notes: string;
  feedback_count: number;
}
interface FeedbackDto {
  id: string;
  partner_id: string;
  quote: string;
  source: string;
  created_by: Person;
  task_key: string | null;
  product_feedback: boolean;
  product_note_key: string | null;
}
interface PartnerDetailDto {
  partner: PartnerDto;
  events: {
    kind: string;
    at: string;
    actor: Person;
    from_stage: string | null;
    to_stage: string | null;
  }[];
  feedback: FeedbackDto[];
  lead_persons: { key: string | null; name: string }[];
}
interface PartnerPageDto {
  items: PartnerDto[];
  next_cursor: string | null;
}

describe('partners (CM4)', () => {
  const partners = async (k = 'MC-1', query = '') =>
    json<PartnerPageDto>(await request(`campaigns/${k}/partners${query}`));
  const byName = async (name: string): Promise<PartnerDto> => {
    const found = (await partners()).items.find((p) => p.person.name === name);
    if (!found) throw new Error(`No partner ${name}`);
    return found;
  };
  const detail = async (id: string) =>
    json<PartnerDetailDto>(await request(`campaigns/MC-1/partners/${id}`));
  const url = (id: string, tail = '') => `campaigns/MC-1/partners/${id}${tail}`;
  const del = (path: string, headers: Record<string, string> = {}) =>
    request(path, 'DELETE', undefined, { ...key(), ...headers });
  const addPartner = async (body: object): Promise<PartnerDto> => {
    const response = await post('campaigns/MC-1/partners', body);
    expect(response.status).toBe(201);
    return json<PartnerDto>(response);
  };

  it('lists the five bloggers of the mockup by name', async () => {
    const page = await partners();
    expect(page.next_cursor).toBeNull();
    expect(page.items.map((p) => [p.person.name, p.outlet, p.stage])).toEqual([
      ['Ravi Menon', 'Commit Notes', 'followed_up'],
      ['Lena Fischer', 'Refactor Weekly', 'review_published'],
      ['Marcus Cole', 'The Agentic Dev', 'access_granted'],
      ['Aiko Tanaka', 'Pull Request Club', 'replied'],
      ['Omar Haddad', 'Stack Notes', 'contacted'],
    ]);
    expect((await partners('MC-2')).items).toEqual([]);
  });

  it('gives the access, deliverables, reach and cost of Ravi Menon', async () => {
    const ravi = await byName('Ravi Menon');
    expect(ravi.access).toMatchObject({
      kind: 'trial',
      length_days: 60,
      expires_at: '2026-12-04',
    });
    expect(ravi.deliverables.map((d) => [d.title, d.status])).toEqual([
      ['Review post', 'published'],
      ['Second post (asked)', 'planned'],
    ]);
    expect(ravi.deliverables[0]).toMatchObject({
      url: 'https://commitnotes.example/reviews/acme',
      published_on: '2026-10-11',
    });
    expect(ravi.reach).toMatchObject({ audience: 12400 });
    expect(ravi.cost).toEqual([{ amount_minor: 78000, currency: 'USD' }]);
    expect(ravi).toMatchObject({ feedback_count: 2, leads: 1, access_proposal: null });
    expect((await byName('Aiko Tanaka')).access).toBeNull();
  });

  it('reports traffic from the link with sign-ups null, and null without a link', async () => {
    const ravi = await byName('Ravi Menon');
    expect(ravi.link?.code).toBe('cn-rev');
    expect(ravi.traffic).toMatchObject({ visits: 1180, signups: null });
    const lena = await byName('Lena Fischer');
    expect(lena.traffic).toMatchObject({ visits: 840, signups: null });
    const marcus = await byName('Marcus Cole');
    expect(marcus.link).toBeNull();
    expect(marcus.traffic).toBeNull();
  });

  it('filters by stage and pages with a cursor', async () => {
    const replied = await partners('MC-1', '?stage=replied');
    expect(replied.items.map((p) => p.person.name)).toEqual(['Aiko Tanaka']);
    const first = await partners('MC-1', '?limit=2');
    expect(first.items).toHaveLength(2);
    expect(first.next_cursor).not.toBeNull();
    const second = await partners('MC-1', `?limit=2&cursor=${first.next_cursor ?? ''}`);
    expect(second.items.map((p) => p.person.name)).toEqual(['Marcus Cole', 'Aiko Tanaka']);
    expect((await request('campaigns/MC-1/partners?stage=nope')).status).toBe(422);
  });

  it('reads one partner with its history newest first, its feedback and its lead people', async () => {
    const ravi = await byName('Ravi Menon');
    const response = await request(url(ravi.id));
    expect(response.headers.get('ETag')).toBe('"1"');
    const d = await json<PartnerDetailDto>(response);
    expect(d.partner.id).toBe(ravi.id);
    expect(d.events[0]).toMatchObject({ kind: 'stage', to_stage: 'followed_up' });
    expect(d.events.at(-1)).toMatchObject({ kind: 'created' });
    expect(d.feedback.map((f) => f.task_key)).toEqual([null, 'T-199']);
    expect(d.feedback[1]?.created_by.name).toBe('Sofia Reyes');
    expect(d.lead_persons).toEqual([{ key: 'P-12', name: 'Elena Petrova' }]);
    expect((await request(url('0198c000-0000-7000-8000-00000000dead'))).status).toBe(404);
    expect((await request('campaigns/MC-2/partners/' + ravi.id)).status).toBe(404);
  });

  it('hides partners from a guest', async () => {
    startMockSession(gwen);
    expect((await request('campaigns/MC-1/partners')).status).toBe(404);
  });

  describe('create', () => {
    it('adds an existing CRM person as researching with a created event', async () => {
      const response = await post('campaigns/MC-1/partners', {
        person_key: 'P-40',
        outlet: 'DevByte',
        outlet_url: 'https://devbyte.example',
        company_key: 'C-quillstack',
        notes: 'Met at a meetup',
      });
      expect(response.status).toBe(201);
      expect(response.headers.get('ETag')).toBe('"1"');
      const created = await json<PartnerDto>(response);
      expect(created).toMatchObject({
        campaign_key: 'MC-1',
        version: 1,
        person: { key: 'P-40', name: 'Nora Quist' },
        company: { key: 'C-quillstack', name: 'Quillstack' },
        stage: 'researching',
        access: null,
        traffic: null,
        link: null,
        feedback_count: 0,
        cost: [],
      });
      expect((await detail(created.id)).events.map((e) => e.kind)).toEqual(['created']);
      expect((await partners()).items).toHaveLength(6);
    });

    it('creates a new person, and finds an existing one by email', async () => {
      const fresh = await addPartner({
        new_person: { full_name: 'Tess Alvarez', email: 'tess@mintlog.example' },
        outlet: 'Mint Log',
      });
      expect(fresh.person.name).toBe('Tess Alvarez');
      expect(fresh.person.key).toMatch(/^P-\d+$/);
      const found = await addPartner({
        new_person: { full_name: 'Someone Else', email: 'Idris.Bello@shiplog.example' },
        outlet: 'Ship Log',
        stage: 'contacted',
      });
      expect(found.person).toEqual({ key: 'P-41', name: 'Idris Bello' });
      expect(found.stage).toBe('contacted');
    });

    it('refuses a person who is already a partner here with partner_exists', async () => {
      const response = await post('campaigns/MC-1/partners', {
        person_key: 'P-31',
        outlet: 'Commit Notes again',
      });
      expect(response.status).toBe(409);
      expect((await problemOf(response)).module_code).toBe('campaigns.partner_exists');
      const byEmail = await post('campaigns/MC-1/partners', {
        new_person: { full_name: 'Ravi', email: 'ravi.menon@commitnotes.example' },
        outlet: 'x',
      });
      expect((await problemOf(byEmail)).module_code).toBe('campaigns.partner_exists');
      expect((await partners()).items).toHaveLength(5);
    });

    it('needs exactly one person form, an outlet and a known person, company and stage', async () => {
      const both = await post('campaigns/MC-1/partners', {
        person_key: 'P-40',
        new_person: { full_name: 'x' },
        outlet: 'x',
      });
      expect(both.status).toBe(422);
      expect((await problemOf(both)).errors?.[0]?.pointer).toBe('/person_key');
      const none = await post('campaigns/MC-1/partners', { outlet: 'x' });
      expect(none.status).toBe(422);
      const noOutlet = await post('campaigns/MC-1/partners', { person_key: 'P-40', outlet: ' ' });
      expect((await problemOf(noOutlet)).errors?.[0]?.pointer).toBe('/outlet');
      const unknown = await post('campaigns/MC-1/partners', { person_key: 'P-99', outlet: 'x' });
      expect((await problemOf(unknown)).errors?.[0]?.pointer).toBe('/person_key');
      const company = await post('campaigns/MC-1/partners', {
        person_key: 'P-40',
        outlet: 'x',
        company_key: 'C-nowhere',
      });
      expect((await problemOf(company)).errors?.[0]?.pointer).toBe('/company_key');
      const stage = await post('campaigns/MC-1/partners', {
        person_key: 'P-40',
        outlet: 'x',
        stage: 'nope',
      });
      expect((await problemOf(stage)).errors?.[0]?.pointer).toBe('/stage');
    });

    it('refuses to start a partner at access_granted without access', async () => {
      const response = await post('campaigns/MC-1/partners', {
        person_key: 'P-40',
        outlet: 'x',
        stage: 'access_granted',
      });
      expect(response.status).toBe(422);
      expect((await problemOf(response)).module_code).toBe('campaigns.partner_stage_needs_access');
    });

    it('refuses a closed campaign and a non-member', async () => {
      const closed = await post('campaigns/MC-8/partners', { person_key: 'P-40', outlet: 'x' });
      expect(closed.status).toBe(409);
      expect((await problemOf(closed)).module_code).toBe('campaigns.closed');
      startMockSession(tom);
      expect(
        (await post('campaigns/MC-1/partners', { person_key: 'P-40', outlet: 'x' })).status,
      ).toBe(403);
    });
  });

  describe('patch', () => {
    it('edits fields, bumps the version and answers the new ETag', async () => {
      const aiko = await byName('Aiko Tanaka');
      const response = await patch(
        url(aiko.id),
        {
          notes: 'Go-ahead received',
          outlet_url: null,
          fee: { amount_minor: 25000, currency: 'USD' },
          value_given: { amount_minor: 5000, currency: 'EUR' },
          reach: { audience: 3100, as_of: '2026-10-20', source: 'Newsletter dashboard' },
        },
        match(aiko.version),
      );
      expect(response.status).toBe(200);
      expect(response.headers.get('ETag')).toBe('"2"');
      const after = await json<PartnerDto>(response);
      expect(after).toMatchObject({
        version: 2,
        notes: 'Go-ahead received',
        outlet_url: null,
        reach: { audience: 3100 },
      });
      expect(after.cost).toEqual([
        { amount_minor: 5000, currency: 'EUR' },
        { amount_minor: 25000, currency: 'USD' },
      ]);
      const kinds = (await detail(aiko.id)).events.map((e) => e.kind);
      expect(kinds).toContain('reach');
      const cleared = await json<PartnerDto>(await patch(url(aiko.id), { reach: null, fee: null }));
      expect(cleared).toMatchObject({ reach: null, fee: null, version: 3 });
    });

    it('answers 412 with the current version for a stale If-Match', async () => {
      const aiko = await byName('Aiko Tanaka');
      await patch(url(aiko.id), { notes: 'a' }, match(1));
      const stale = await patch(url(aiko.id), { notes: 'b' }, match(1));
      expect(stale.status).toBe(412);
      expect((await problemOf(stale)).current_version).toBe(2);
      expect((await byName('Aiko Tanaka')).notes).toBe('a');
    });

    it('replaces the deliverables: an id edits, no id adds, missing ones go', async () => {
      const ravi = await byName('Ravi Menon');
      const [review] = ravi.deliverables;
      const response = await patch(url(ravi.id), {
        deliverables: [
          { id: review?.id, kind: 'review', title: 'Review post', status: 'published' },
          { kind: 'video', title: 'Walkthrough video', due: '2026-12-01' },
        ],
      });
      expect(response.status).toBe(200);
      const after = await json<PartnerDto>(response);
      expect(after.deliverables.map((d) => [d.kind, d.status])).toEqual([
        ['review', 'published'],
        ['video', 'planned'],
      ]);
      expect(after.deliverables[0]?.id).toBe(review?.id);
      expect(after.deliverables[1]?.id).not.toBe(review?.id);
    });

    it('rejects bad fields with a pointer and changes nothing', async () => {
      const aiko = await byName('Aiko Tanaka');
      const cases: [object, string][] = [
        [{ outlet: '' }, '/outlet'],
        [{ notes: 'x'.repeat(5001) }, '/notes'],
        [{ company_key: 'C-nowhere' }, '/company_key'],
        [{ fee: { amount_minor: -1, currency: 'USD' } }, '/fee'],
        [{ reach: { audience: 1, as_of: 'soon', source: 'x' } }, '/reach/as_of'],
        [{ deliverables: [{ kind: 'tweet', title: 'x' }] }, '/deliverables/0/kind'],
        [{ deliverables: [{ kind: 'post', title: 'x', id: 'nope' }] }, '/deliverables/0/id'],
        [{ colour: 'red' }, '/colour'],
      ];
      for (const [body, pointer] of cases) {
        const response = await patch(url(aiko.id), body);
        expect(response.status).toBe(422);
        expect((await problemOf(response)).errors?.[0]?.pointer).toBe(pointer);
      }
      expect((await byName('Aiko Tanaka')).version).toBe(1);
    });
  });

  describe('move', () => {
    it('moves a partner, records the note in the history and bumps the version', async () => {
      const omar = await byName('Omar Haddad');
      const response = await post(url(omar.id, ':move'), { stage: 'replied', note: 'Answered' });
      expect(response.status).toBe(200);
      const moved = await json<PartnerDto>(response);
      expect(moved).toMatchObject({ stage: 'replied', version: 2 });
      expect(moved.stage_since).toBe(new Date().toISOString().slice(0, 10));
      const top = (await detail(omar.id)).events[0];
      expect(top).toMatchObject({ kind: 'stage', from_stage: 'contacted', to_stage: 'replied' });
      expect(top?.actor.name).toBe('Maya Lind');
    });

    it('refuses access_granted without recorded access, allows it with', async () => {
      const aiko = await byName('Aiko Tanaka');
      const refused = await post(url(aiko.id, ':move'), { stage: 'access_granted' });
      expect(refused.status).toBe(422);
      expect((await problemOf(refused)).module_code).toBe('campaigns.partner_stage_needs_access');
      const marcus = await byName('Marcus Cole');
      expect((await post(url(marcus.id, ':move'), { stage: 'review_published' })).status).toBe(200);
      expect((await post(url(marcus.id, ':move'), { stage: 'access_granted' })).status).toBe(200);
      expect((await post(url(aiko.id, ':move'), { stage: 'declined' })).status).toBe(200);
    });

    it('keeps a move to the same stage as it is, and honours If-Match and the stage list', async () => {
      const omar = await byName('Omar Haddad');
      const same = await json<PartnerDto>(
        await post(url(omar.id, ':move'), { stage: 'contacted' }),
      );
      expect(same.version).toBe(1);
      const stale = await post(url(omar.id, ':move'), { stage: 'replied' }, match(7));
      expect(stale.status).toBe(412);
      const unknown = await post(url(omar.id, ':move'), { stage: 'lost' });
      expect((await problemOf(unknown)).errors?.[0]?.pointer).toBe('/stage');
    });
  });

  describe('record access', () => {
    const grant = {
      kind: 'trial',
      granted_at: '2026-11-02',
      length_days: 30,
      workspace: 'PR Club',
    };

    it('stores the access, derives the expiry and moves an early stage to access_granted', async () => {
      const aiko = await byName('Aiko Tanaka');
      const response = await post(url(aiko.id, ':recordAccess'), grant);
      expect(response.status).toBe(200);
      const after = await json<PartnerDto>(response);
      expect(after.stage).toBe('access_granted');
      expect(after.access).toMatchObject({
        kind: 'trial',
        granted_at: '2026-11-02',
        length_days: 30,
        expires_at: '2026-12-02',
      });
      const kinds = (await detail(aiko.id)).events.slice(0, 2).map((e) => e.kind);
      expect(kinds).toEqual(['stage', 'access']);
    });

    it('keeps a later stage and takes an explicit expiry', async () => {
      const ravi = await byName('Ravi Menon');
      const after = await json<PartnerDto>(
        await post(url(ravi.id, ':recordAccess'), {
          kind: 'free_plan',
          granted_at: '2026-11-02',
          expires_at: '2027-01-31',
        }),
      );
      expect(after.stage).toBe('followed_up');
      expect(after.access).toMatchObject({ kind: 'free_plan', expires_at: '2027-01-31' });
    });

    it('validates the grant and refuses an agent', async () => {
      const aiko = await byName('Aiko Tanaka');
      const cases: [object, string][] = [
        [{ granted_at: '2026-11-02' }, '/kind'],
        [{ kind: 'trial' }, '/granted_at'],
        [{ kind: 'trial', granted_at: '2026-11-02', length_days: 0 }, '/length_days'],
        [{ kind: 'trial', granted_at: '2026-11-02', expires_at: '2026-10-01' }, '/expires_at'],
      ];
      for (const [body, pointer] of cases) {
        const response = await post(url(aiko.id, ':recordAccess'), body);
        expect(response.status).toBe(422);
        expect((await problemOf(response)).errors?.[0]?.pointer).toBe(pointer);
      }
      const byAgent = await post(url(aiko.id, ':recordAccess'), grant, agent);
      expect(byAgent.status).toBe(403);
      expect((await problemOf(byAgent)).module_code).toBe('campaigns.agent_unsupported');
      expect((await byName('Aiko Tanaka')).access).toBeNull();
    });
  });

  describe('the tracked link', () => {
    it('creates the link once, adds it to the campaign and shows traffic', async () => {
      const aiko = await byName('Aiko Tanaka');
      const response = await post(url(aiko.id, ':createLink'), {
        destination_url: 'https://acme.example/trial',
      });
      expect(response.status).toBe(200);
      const result = await json<{
        partner: PartnerDto;
        link: LinkDto;
        warnings: string[];
      }>(response);
      expect(result.link).toMatchObject({ code: 'pull-request-club', utm_medium: 'partner' });
      expect(result.link.url).toContain('utm_content=pull-request-club');
      expect(result.partner.link?.code).toBe('pull-request-club');
      expect(result.partner.traffic).toMatchObject({ visits: null, signups: null });
      expect(result.warnings).toEqual([]);
      const links = await json<LinkDto[]>(await request('campaigns/MC-1/links'));
      expect(links.map((l) => l.code)).toContain('pull-request-club');
      const again = await post(url(aiko.id, ':createLink'), {
        destination_url: 'https://acme.example/trial',
      });
      expect(again.status).toBe(409);
      expect((await problemOf(again)).module_code).toBe('campaigns.partner_link_exists');
    });

    it('applies the host rules and refuses a partner that already has a link', async () => {
      const omar = await byName('Omar Haddad');
      const elsewhere = await post(url(omar.id, ':createLink'), {
        destination_url: 'https://other.example/trial',
      });
      expect(elsewhere.status).toBe(422);
      expect((await problemOf(elsewhere)).errors?.[0]?.pointer).toBe('/destination_url');
      const ravi = await byName('Ravi Menon');
      const has = await post(url(ravi.id, ':createLink'), {
        destination_url: 'https://acme.example/trial',
      });
      expect((await problemOf(has)).module_code).toBe('campaigns.partner_link_exists');
    });
  });

  describe('delete', () => {
    it('removes a partner, and an agent cannot', async () => {
      const omar = await byName('Omar Haddad');
      const byAgent = await del(url(omar.id), agent);
      expect(byAgent.status).toBe(403);
      expect((await problemOf(byAgent)).module_code).toBe('campaigns.agent_unsupported');
      expect((await del(url(omar.id))).status).toBe(204);
      expect((await partners()).items).toHaveLength(4);
      expect((await del(url(omar.id))).status).toBe(404);
    });
  });

  describe('feedback', () => {
    it('adds a quote newest first, counts it and validates it', async () => {
      const aiko = await byName('Aiko Tanaka');
      const response = await post(url(aiko.id, '/feedback'), {
        quote: 'Pricing page is unclear',
        source: 'Email, Nov 2',
      });
      expect(response.status).toBe(201);
      const feedback = await json<FeedbackDto>(response);
      expect(feedback).toMatchObject({
        partner_id: aiko.id,
        quote: 'Pricing page is unclear',
        task_key: null,
        product_feedback: false,
        product_note_key: null,
        created_by: { name: 'Maya Lind' },
      });
      expect((await detail(aiko.id)).feedback.map((f) => f.id)).toEqual([feedback.id]);
      expect((await byName('Aiko Tanaka')).feedback_count).toBe(1);
      const empty = await post(url(aiko.id, '/feedback'), { quote: ' ' });
      expect((await problemOf(empty)).errors?.[0]?.pointer).toBe('/quote');
    });

    it('deletes a quote, and an agent cannot', async () => {
      const ravi = await byName('Ravi Menon');
      const [newest] = (await detail(ravi.id)).feedback;
      const path = url(ravi.id, `/feedback/${newest?.id ?? ''}`);
      expect((await del(path, agent)).status).toBe(403);
      expect((await del(path)).status).toBe(204);
      expect((await byName('Ravi Menon')).feedback_count).toBe(1);
      expect((await del(path)).status).toBe(404);
    });

    it('makes a task of a quote once, with a derived or a given title', async () => {
      const ravi = await byName('Ravi Menon');
      const [markdown] = (await detail(ravi.id)).feedback;
      const path = url(ravi.id, `/feedback/${markdown?.id ?? ''}:toTask`);
      const made = await json<FeedbackDto>(await post(path, { title: 'Add Markdown export' }));
      expect(made.task_key).toBe('T-900');
      const tasks = await json<TaskRow[]>(await request('campaigns/MC-1/tasks'));
      expect(tasks.find((t) => t.task_key === 'T-900')?.title).toBe('Add Markdown export');
      const again = await json<FeedbackDto>(await post(path, {}));
      expect(again.task_key).toBe('T-900');
      expect(
        (await json<TaskRow[]>(await request('campaigns/MC-1/tasks'))).filter(
          (t) => t.task_key === 'T-901',
        ),
      ).toEqual([]);
      const lena = await byName('Lena Fischer');
      const [quote] = (await detail(lena.id)).feedback;
      const derived = await json<FeedbackDto>(
        await post(url(lena.id, `/feedback/${quote?.id ?? ''}:toTask`), {}),
      );
      expect(derived.task_key).toBe('T-901');
      const row = (await json<TaskRow[]>(await request('campaigns/MC-1/tasks'))).find(
        (t) => t.task_key === 'T-901',
      );
      expect(row?.title).toBe(
        'Partner feedback: Comment order in review threads confused the team',
      );
    });

    it('keeps the task of the fixture quote that already has one', async () => {
      const ravi = await byName('Ravi Menon');
      const withTask = (await detail(ravi.id)).feedback.find((f) => f.task_key === 'T-199');
      expect(withTask?.quote).toBe('Onboarding asks for repo access before showing any value');
      const again = await json<FeedbackDto>(
        await post(url(ravi.id, `/feedback/${withTask?.id ?? ''}:toTask`), {}),
      );
      expect(again.task_key).toBe('T-199');
    });

    it('sends a quote to the product space once, and says when there is no space', async () => {
      const lena = await byName('Lena Fischer');
      const [quote] = (await detail(lena.id)).feedback;
      const path = url(lena.id, `/feedback/${quote?.id ?? ''}:sendToProduct`);
      const sent = await json<FeedbackDto>(await post(path, {}));
      expect(sent).toMatchObject({ product_feedback: true });
      expect(sent.product_note_key).toMatch(/^N-\d+$/);
      const again = await json<FeedbackDto>(await post(path, {}));
      expect(again.product_note_key).toBe(sent.product_note_key);
      const ravi = await byName('Ravi Menon');
      const [other] = (await detail(ravi.id)).feedback;
      mockCampaigns.feedbackSpace = false;
      const missing = await post(url(ravi.id, `/feedback/${other?.id ?? ''}:sendToProduct`), {});
      expect(missing.status).toBe(409);
      expect((await problemOf(missing)).module_code).toBe('campaigns.feedback_space_missing');
    });
  });

  it('announces a change on the campaign topic, and bumps nothing on the campaign', async () => {
    const aiko = await byName('Aiko Tanaka');
    const before = (await get('MC-1')).version;
    await patch(url(aiko.id), { notes: 'x' });
    expect(
      recordedMockChanges().some(
        (c) =>
          c.topics.includes('entity:MC-1') && c.frame['event_type'] === 'campaigns.partner.updated',
      ),
    ).toBe(true);
    expect((await get('MC-1')).version).toBe(before);
  });
});

function tomId(): string {
  return tom;
}
