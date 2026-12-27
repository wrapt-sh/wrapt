import { describe, expect, it } from 'vitest';
import { resetMockCrm } from './crm';
import { MOCK_USERS } from './fixtures';
import { recordedMockChanges } from './realtime';
import { startMockSession } from './state';
import { gwen, maya, mockServer, request, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface Card {
  deal: string;
  company: string;
  company_name: string;
  stage: string;
  rank: string;
  value_cents: number | null;
  seats: number | null;
  version: number;
  status: string;
}
interface Column {
  key: string;
  name: string;
  kind: string;
  count: number;
  value_cents: number;
  cards: Card[];
  next_cursor: string | null;
}
interface Problem {
  code: string;
  status: number;
  existing?: string;
  current_version?: number;
  errors?: { pointer: string }[];
}
interface DealDto {
  key: string;
  stage: string;
  status: string;
  rank: string;
  version: number;
  lost_reason: string | null;
  next_action: { task_key: string; kind: string; due: string } | null;
}
interface CompanyDto {
  key: string;
  name: string;
  version: number;
  deal: DealDto | null;
  deals: { key: string; status: string }[];
  contacts: { emails: { email: string }[]; pii_masked: boolean }[];
}

mockServer(resetMockCrm);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `crm-${String((counter += 1))}` });
const post = (path: string, body: unknown = {}, headers: Record<string, string> = {}) =>
  request(path, 'POST', body, { ...key(), ...headers });
const patch = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  request(path, 'PATCH', body, { ...key(), ...headers });
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });
const board = async (query = '') =>
  json<{ pipeline: { slug: string; stages: { key: string }[] }; stages: Column[] }>(
    await request(`crm/pipelines/sales/board${query}`),
  );

describe('the mockup data (CC4b P1)', () => {
  it('keeps the mockup order: Kestrel Robotics is C-1 and D-1, its contact P-1', async () => {
    const company = await json<CompanyDto>(await request('companies/C-1'));
    expect(company.name).toBe('Kestrel Robotics');
    expect(company.deal?.key).toBe('D-1');
    const last = await json<CompanyDto>(await request('companies/C-12'));
    expect(last.name).toBe('Orbital Freight');
    const person = await json<{ full_name: string }>(await request('people/P-1'));
    expect(person.full_name).toBe('Jonas Weber');
  });

  it('serves the six stages with the mockup totals', async () => {
    const { stages, pipeline } = await board();
    expect(pipeline.stages.map((s) => s.key)).toEqual([
      'inbound',
      'contacted',
      'demo',
      'pilot',
      'won',
      'lost',
    ]);
    const pilot = stages.find((s) => s.key === 'pilot');
    // Northwind 240 + Quillstack 120 seats at $80.
    expect(pilot).toMatchObject({ count: 2, value_cents: 360 * 8000 });
    expect(stages.find((s) => s.key === 'lost')?.value_cents).toBe(0);
    expect(stages.map((s) => s.count)).toEqual([3, 2, 2, 2, 2, 1]);
  });

  it('answers 401 without a session', async () => {
    const { endMockSession } = await import('./state');
    endMockSession();
    expect((await request('crm/pipelines/sales/board')).status).toBe(401);
  });
});

describe('lists', () => {
  it('lists companies by view with a total, sorts and pages', async () => {
    const page = await json<{
      items: { key: string; name: string }[];
      next_cursor: string | null;
      total: number;
    }>(await request('companies?limit=5&include_total=true&sort=-name'));
    expect(page.total).toBe(12);
    expect(page.items).toHaveLength(5);
    expect(page.items[0]?.name).toBe('Tessellate AI');
    const next = await json<{ items: unknown[] }>(
      await request(`companies?limit=5&cursor=${page.next_cursor ?? ''}`),
    );
    expect(next.items).toHaveLength(5);
    const hidden = await json<{ items: unknown[] }>(await request('companies?view=hidden'));
    expect(hidden.items).toEqual([]);
    expect((await request('companies?view=nope')).status).toBe(422);
    const views = await json<{ key: string; default: boolean }[]>(await request('companies/views'));
    expect(views.map((v) => v.key)).toEqual(['relevant', 'all', 'hidden', 'customers']);
    // Customers: the paying companies and those won, active only.
    const customers = await json<{ items: { name: string }[] }>(
      await request('companies?view=customers'),
    );
    const names = customers.items.map((r) => r.name);
    expect(names).toContain('Pinecrest Games');
    expect(names).toContain('Northwind Logistics');
    expect(names).not.toContain('Kestrel Robotics');
  });

  it('carries the list columns on company rows like the backend', async () => {
    type Row = {
      key: string;
      deal: string | null;
      stage: string | null;
      value_cents: number | null;
      use_cases: string[];
      next_action: { task_key: string } | null;
      closed_deal: string | null;
      closed_stage: string | null;
    };
    const rows = (await json<{ items: Row[] }>(await request('companies?limit=50'))).items;
    const kestrel = rows.find((r) => r.key === 'C-1');
    expect(kestrel?.deal).toBe('D-1');
    expect(kestrel?.value_cents).toBeGreaterThan(0);
    expect(kestrel?.closed_deal).toBeNull();
    expect(kestrel?.use_cases.length).toBeGreaterThan(0);
    // Closed-only: deal and stage stay the open deal's (none); the closed one is separate.
    const closed = rows.find((r) => r.key === 'C-12');
    expect(closed).toMatchObject({
      deal: null,
      stage: null,
      value_cents: null,
      next_action: null,
      closed_deal: 'D-12',
      closed_stage: 'lost',
    });
    // Every row carries the agents list.
    expect(rows.every((r) => Array.isArray(r.use_cases))).toBe(true);
  });

  it('carries the primary email on person rows, masked without crm.pii', async () => {
    type Row = { key: string; email: string | null; pii_masked: boolean };
    const full = (await json<{ items: Row[] }>(await request('people'))).items;
    expect(full.find((p) => p.key === 'P-1')).toMatchObject({
      email: 'jonas@kestrel-robotics.example',
      pii_masked: false,
    });
    startMockSession(tom);
    const masked = (await json<{ items: Row[] }>(await request('people'))).items;
    expect(masked.find((p) => p.key === 'P-1')).toMatchObject({
      email: 'j•••@kestrel-robotics.example',
      pii_masked: true,
    });
    expect(JSON.stringify(masked)).not.toContain('jonas@');
  });

  it('answers a user handle in the query with the 400 the backend gives; ids and @me work', async () => {
    const res = await request('companies?q=owner:@maya');
    expect(res.status).toBe(400);
    const body = await json<{ code: string; errors: { pointer: string; code: string }[] }>(res);
    expect(body.code).toBe('invalid_query');
    expect(body.errors[0]).toMatchObject({ pointer: '/q', code: 'invalid_value' });
    expect((await request('companies?q=owner:@me')).status).toBe(200);
    expect((await request(`companies?q=owner:${maya}`)).status).toBe(200);
    expect((await request('companies?q=owner:none')).status).toBe(200);
  });

  it('filters companies and cards with the text DSL', async () => {
    const mine = await json<{ items: { name: string }[] }>(await request('companies?q=owner:@me'));
    expect(mine.items.map((c) => c.name).sort()).toEqual([
      'Fernhill Studio',
      'Larkspur Bank',
      'Quillstack',
    ]);
    const text = await json<{ items: { name: string }[] }>(await request('companies?q=wind'));
    expect(text.items.map((c) => c.name)).toEqual(['Northwind Logistics']);
    expect((await request('companies?q=bogus:1')).status).toBe(422);
    const cards = await json<{ items: Card[] }>(await request('deals?q=stage:demo'));
    expect(cards.items.map((c) => c.company_name).sort()).toEqual(['Halcyon Pay', 'Larkspur Bank']);
    const people = await json<{ items: { key: string; full_name: string }[] }>(
      await request('people?q=elena'),
    );
    expect(people.items.map((p) => p.full_name)).toEqual(['Elena Varga']);
  });

  it('filters the board by owner', async () => {
    const { stages } = await board('?q=owner:%40me');
    expect(stages.map((s) => s.count)).toEqual([0, 0, 1, 1, 1, 0]);
  });
});

describe('the board continuation', () => {
  it('returns next_cursor when a column is longer than limit_per_stage and serves the rest', async () => {
    const first = await board('?limit_per_stage=2');
    const inbound = first.stages.find((s) => s.key === 'inbound');
    expect(inbound?.cards).toHaveLength(2);
    expect(inbound?.count).toBe(3);
    expect(inbound?.next_cursor).toEqual(expect.any(String));
    expect(first.stages.find((s) => s.key === 'demo')?.next_cursor).toBeNull();
    const second = await json<Column>(
      await request(
        `crm/pipelines/sales/board/stages/inbound?cursor=${inbound?.next_cursor ?? ''}&limit=2`,
      ),
    );
    expect(second.cards).toHaveLength(1);
    expect(second.next_cursor).toBeNull();
    const all = [...(inbound?.cards ?? []), ...second.cards].map((c) => c.deal);
    expect(new Set(all).size).toBe(3);
  });

  it('refuses a cursor from another stage and unknown stages', async () => {
    const first = await board('?limit_per_stage=1');
    const cursor = first.stages.find((s) => s.key === 'inbound')?.next_cursor ?? '';
    const response = await request(`crm/pipelines/sales/board/stages/demo?cursor=${cursor}`);
    expect(response.status).toBe(422);
    expect((await request('crm/pipelines/sales/board/stages/nowhere')).status).toBe(404);
  });
});

describe('move, close and reopen', () => {
  it('moves a card between open columns with anchors and keeps the order', async () => {
    const before = await board();
    const demo = before.stages.find((s) => s.key === 'demo');
    const anchor = demo?.cards[0]?.deal ?? '';
    const moved = await post('deals/D-5:move', { stage: 'demo', after: anchor });
    expect(moved.status).toBe(200);
    const deal = await json<DealDto>(moved);
    expect(deal.stage).toBe('demo');
    const after = await board();
    const keys = after.stages.find((s) => s.key === 'demo')?.cards.map((c) => c.deal);
    expect(keys).toEqual([anchor, 'D-5', demo?.cards[1]?.deal]);
    expect(after.stages.find((s) => s.key === 'contacted')?.count).toBe(1);
    const reorder = await post('deals/D-5:move', { before: anchor });
    expect((await json<DealDto>(reorder)).stage).toBe('demo');
    const top = (await board()).stages.find((s) => s.key === 'demo')?.cards[0]?.deal;
    expect(top).toBe('D-5');
  });

  it('refuses an anchor outside the target column and a move into Won', async () => {
    const bad = await post('deals/D-5:move', { stage: 'demo', after: 'D-1' });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/after');
    expect((await post('deals/D-5:move', { stage: 'won' })).status).toBe(422);
  });

  it('answers 412 on a stale If-Match with the current version', async () => {
    const response = await post('deals/D-5:move', { stage: 'demo' }, match(9));
    expect(response.status).toBe(412);
    expect((await json<Problem>(response)).current_version).toBe(1);
    expect((await post('deals/D-5:move', { stage: 'demo' }, match(1))).status).toBe(200);
  });

  it('closes won and lost with a reason, moves a closed card between outcomes', async () => {
    const won = await json<DealDto>(await post('deals/D-9:close', { outcome: 'won' }));
    expect(won).toMatchObject({ stage: 'won', status: 'won' });
    const lost = await json<DealDto>(
      await post('deals/D-9:close', { outcome: 'lost', reason: 'No budget this year' }),
    );
    expect(lost).toMatchObject({
      stage: 'lost',
      status: 'lost',
      lost_reason: 'No budget this year',
    });
    const { stages } = await board();
    expect(stages.find((s) => s.key === 'lost')?.cards.map((c) => c.deal)).toContain('D-9');
    expect((await post('deals/D-9:close', { outcome: 'maybe' })).status).toBe(422);
  });

  it('reopens a closed deal into an open stage', async () => {
    const reopened = await json<DealDto>(await post('deals/D-12:reopen', { stage: 'contacted' }));
    expect(reopened).toMatchObject({ stage: 'contacted', status: 'open', lost_reason: null });
    expect((await post('deals/D-12:reopen', { stage: 'contacted' })).status).toBe(409);
    expect((await post('deals/D-11:reopen', { stage: 'won' })).status).toBe(422);
  });

  it('answers 409 with the open deal when the company has another open deal', async () => {
    const created = await json<DealDto>(await post('deals', { company: 'C-12', stage: 'inbound' }));
    expect(created.key).toBe('D-13');
    const response = await post('deals/D-12:reopen', { stage: 'demo' });
    expect(response.status).toBe(409);
    expect((await json<Problem>(response)).existing).toBe('D-13');
    expect((await post('deals', { company: 'C-12' })).status).toBe(409);
  });

  it('lists a closed deal on its company, open first', async () => {
    const company = await json<CompanyDto>(await request('companies/C-12'));
    expect(company.deal).toBeNull();
    expect(company.deals).toEqual([expect.objectContaining({ key: 'D-12', status: 'lost' })]);
  });

  it('commits realtime changes on the deal collection', async () => {
    await post('deals/D-5:move', { stage: 'demo' });
    const last = recordedMockChanges().at(-1);
    expect(last?.topics).toEqual(expect.arrayContaining(['collection:deals', 'entity:D-5']));
  });
});

describe('creating and editing companies', () => {
  it('creates a company with an Inbound deal', async () => {
    const response = await post('companies', {
      name: 'Alder Software',
      website: 'https://www.alder-software.example/pricing',
      deal: { stage: 'inbound' },
      custom: { seats: 12 },
    });
    expect(response.status).toBe(201);
    const company = await json<CompanyDto>(response);
    expect(company).toMatchObject({ key: 'C-13', name: 'Alder Software' });
    expect(company.deal).toMatchObject({ key: 'D-13', stage: 'inbound', status: 'open' });
    expect(response.headers.get('ETag')).toBe('"1"');
  });

  it('answers 409 with the existing company on a duplicate domain', async () => {
    const response = await post('companies', {
      name: 'Kestrel again',
      website: 'kestrel-robotics.example',
    });
    expect(response.status).toBe(409);
    expect((await json<Problem>(response)).existing).toBe('C-1');
    expect((await post('companies', { name: ' ' })).status).toBe(422);
  });

  it('resolves a domain to its company and a free-mail address to nothing', async () => {
    const hit = await json<{ company: { key: string; name: string }; rule: string }>(
      await request('crm/resolve?domain=kestrel-robotics.example'),
    );
    expect(hit).toMatchObject({
      company: { key: 'C-1', name: 'Kestrel Robotics' },
      rule: 'domain_exact',
    });
    const miss = await json<{ company?: unknown }>(
      await request('crm/resolve?domain=nobody.example'),
    );
    expect(miss.company).toBeUndefined();
    const free = await json<{ rule: string }>(await request('crm/resolve?domain=gmail.com'));
    expect(free.rule).toBe('free_mail');
    expect((await request('crm/resolve')).status).toBe(422);
  });

  it('patches a company with a version check and custom merge', async () => {
    const response = await patch(
      'companies/C-2',
      { owner_id: maya, custom: { seats: 31, org_size: null } },
      match(1),
    );
    expect(response.status).toBe(200);
    const company = await json<CompanyDto & { owner_id: string; custom: Record<string, unknown> }>(
      response,
    );
    expect(company).toMatchObject({ version: 2, owner_id: maya });
    expect(company.custom['seats']).toBe(31);
    expect(company.custom).not.toHaveProperty('org_size');
    expect((await patch('companies/C-2', { name: 'X' }, match(1))).status).toBe(412);
  });

  it('manages contacts and domains', async () => {
    const added = await post('companies/C-2/contacts', {
      person: {
        full_name: 'Noor Ali',
        emails: [{ email: 'noor@tessellate.example', primary: true }],
      },
      title: 'CPO',
    });
    expect(added.status).toBe(201);
    const moved = await patch('companies/C-2/contacts/P-3', { title: 'Founder' });
    expect(moved.status).toBe(404);
    const patched = await patch('companies/C-2/contacts/P-2', {
      title: 'Chief Technology Officer',
    });
    expect(patched.status).toBe(200);
    expect((await request('companies/C-2/contacts/P-2', 'DELETE', undefined, key())).status).toBe(
      204,
    );
    const domain = await post('companies/C-2/domains', { domain: 'tessellate.example' });
    expect(domain.status).toBe(200);
    expect(
      (await post('companies/C-2/domains', { domain: 'kestrel-robotics.example' })).status,
    ).toBe(409);
    const removed = await request(
      'companies/C-2/domains/tessellate.example',
      'DELETE',
      undefined,
      key(),
    );
    expect(removed.status).toBe(200);
  });

  it('deletes and restores a company', async () => {
    expect((await request('companies/C-3', 'DELETE', undefined, key())).status).toBe(204);
    expect(
      (await json<{ items: unknown[] }>(await request('companies?view=hidden'))).items,
    ).toHaveLength(1);
    expect((await json<{ items: unknown[] }>(await request('deals?limit=50'))).items).toHaveLength(
      11,
    );
    expect((await post('companies/C-3:restore')).status).toBe(200);
  });
});

describe('next action', () => {
  it('creates a Tasks task once and moves its date on the second set', async () => {
    const set = await json<DealDto>(
      await post('deals/D-2:setNextAction', {
        kind: 'follow_up',
        due: '2026-10-28',
        request_id: 'r-1',
      }),
    );
    expect(set.next_action).toMatchObject({ kind: 'follow_up', due: '2026-10-28' });
    const first = set.next_action?.task_key ?? '';
    expect(first).toMatch(/^T-\d+$/);
    const again = await json<DealDto>(
      await post('deals/D-2:setNextAction', {
        kind: 'meeting',
        due: '2026-10-30',
        request_id: 'r-2',
      }),
    );
    expect(again.next_action).toMatchObject({
      kind: 'meeting',
      due: '2026-10-30',
      task_key: first,
    });
    expect(
      (await post('deals/D-2:setNextAction', { kind: 'meeting', due: 'soon', request_id: 'r' }))
        .status,
    ).toBe(422);
    expect(
      (
        await post('deals/D-12:setNextAction', {
          kind: 'meeting',
          due: '2026-10-30',
          request_id: 'r',
        })
      ).status,
    ).toBe(409);
  });
});

describe('pipeline, stages and suggestions', () => {
  it('renames a stage and edits the lost reasons', async () => {
    const renamed = await json<{ stages: { key: string; name: string }[]; version: number }>(
      await patch('crm/pipelines/sales/stages/demo', { name: 'Product demo' }),
    );
    expect(renamed.stages.find((s) => s.key === 'demo')?.name).toBe('Product demo');
    const { stages } = await board();
    expect(stages.find((s) => s.key === 'demo')?.name).toBe('Product demo');
    expect((await patch('crm/pipelines/sales/stages/demo', { name: '' })).status).toBe(422);
    const pipeline = await json<{ lost_reasons: string[] }>(
      await patch('crm/pipelines/sales', { lost_reasons: ['A', 'B'] }),
    );
    expect(pipeline.lost_reasons).toEqual(['A', 'B']);
    const list = await json<unknown[]>(await request('crm/pipelines'));
    expect(list).toHaveLength(1);
  });

  it('adds and ignores suggested companies', async () => {
    const open = await json<{ domain: string }[]>(await request('crm/suggestions'));
    expect(open.map((s) => s.domain)).toEqual(['cobaltworks.example', 'lumen-labs.example']);
    const added = await post('crm/suggestions/cobaltworks.example:add', { create_deal: true });
    expect(added.status).toBe(201);
    expect((await json<CompanyDto>(added)).name).toBe('Cobalt Works');
    expect((await post('crm/suggestions/lumen-labs.example:ignore')).status).toBe(204);
    expect(await json<unknown[]>(await request('crm/suggestions'))).toEqual([]);
    expect((await post('crm/suggestions/cobaltworks.example:add', {})).status).toBe(404);
  });

  it('serves field definitions, overrides and the CSV export', async () => {
    const fields = await json<{ entity: string; key: string }[]>(
      await request('crm/fields?entity=deal'),
    );
    expect(fields).toEqual([expect.objectContaining({ entity: 'deal', key: 'pilot_start' })]);
    const set = await post('crm/match-overrides', {
      subject_kind: 'domain',
      subject_key: 'x.example',
      target: 'C-1',
    });
    expect(set.status).toBe(201);
    const id = (await json<{ id: string }>(set)).id;
    expect((await request(`crm/match-overrides/${id}`, 'DELETE', undefined, key())).status).toBe(
      204,
    );
    const csv = await request('crm/export?entity=companies');
    expect(csv.headers.get('Content-Type')).toBe('text/csv');
    expect(await csv.text()).toContain('C-1,Kestrel Robotics');
    expect((await request('crm/export?entity=x')).status).toBe(422);
  });
});

describe('the timeline', () => {
  it('lists newest first, filters by kind group and counts items the viewer cannot read', async () => {
    const all = await json<{
      items: { kind: string }[];
      hidden_count: number;
      next_cursor: string | null;
    }>(await request('companies/C-1/timeline'));
    expect(all.hidden_count).toBe(1);
    expect(all.items.map((i) => i.kind)).toEqual(
      expect.arrayContaining(['crm.created', 'crm.stage_changed', 'meeting.held', 'task.created']),
    );
    const crm = await json<{ items: { kind: string }[]; hidden_count: number }>(
      await request('companies/C-1/timeline?kinds=crm'),
    );
    expect(crm.items.every((i) => i.kind.startsWith('crm.'))).toBe(true);
    expect(crm.hidden_count).toBe(0);
    const page = await json<{ items: unknown[]; next_cursor: string | null }>(
      await request('companies/C-1/timeline?limit=1'),
    );
    expect(page.items).toHaveLength(1);
    expect(page.next_cursor).toEqual(expect.any(String));
    expect((await request('companies/C-1/timeline?kinds=bogus')).status).toBe(422);
  });
});

describe('data classes', () => {
  it('masks contact emails without crm.pii and shows them with it', async () => {
    const full = await json<CompanyDto>(await request('companies/C-1'));
    expect(full.contacts[0]).toMatchObject({ pii_masked: false });
    expect(full.contacts[0]?.emails[0]?.email).toBe('jonas@kestrel-robotics.example');
    startMockSession(tom);
    const masked = await json<CompanyDto>(await request('companies/C-1'));
    expect(masked.contacts[0]).toMatchObject({ pii_masked: true });
    expect(masked.contacts[0]?.emails[0]?.email).toBe('j•••@kestrel-robotics.example');
    expect((await request('crm/resolve?email=jonas@kestrel-robotics.example')).status).toBe(403);
    startMockSession(gwen);
    expect((await request('companies/C-1')).status).toBe(200);
  });

  it('knows the module users', () => {
    expect(MOCK_USERS[0]?.dataClasses).toContain('crm.pii');
  });
});

describe('references', () => {
  it('resolves C, D and P refs with the stage as the chip state', async () => {
    const out = await json<{
      items: { ref: string; chip_state: string | null; title: string | null }[];
    }>(await request('refs:resolve?refs=C-6,D-6,P-1'));
    expect(out.items).toEqual([
      expect.objectContaining({ ref: 'C-6', chip_state: 'demo', title: 'Halcyon Pay' }),
      expect.objectContaining({ ref: 'D-6', chip_state: 'demo', title: 'Halcyon Pay' }),
      expect.objectContaining({ ref: 'P-1', title: 'Jonas Weber' }),
    ]);
  });

  it('resolves C-12 to Orbital Freight: the shell merge fixture lives at C-912 (P5)', async () => {
    const out = await json<{
      items: { ref: string; state: string; title: string | null; canonical_ref: string }[];
    }>(await request('refs:resolve?refs=C-12,C-912'));
    expect(out.items[0]).toMatchObject({ ref: 'C-12', state: 'active', title: 'Orbital Freight' });
    expect(out.items[1]).toMatchObject({ ref: 'C-912', state: 'merged', canonical_ref: 'C-7' });
  });
});

describe('search (P5)', () => {
  interface Group {
    kind: string;
    items: {
      ref: string;
      title: string;
      subtitle: string | null;
      chip: { status: string | null };
    }[];
  }

  it('finds Kestrel as the CRM company C-1, its deal and its person', async () => {
    const out = await json<{ groups: Group[] }>(await request('search?q=kestrel&limit=5'));
    const company = out.groups.find((g) => g.kind === 'company');
    expect(company?.items).toEqual([
      expect.objectContaining({
        ref: 'C-1',
        title: 'Kestrel Robotics',
        chip: { status: 'inbound' },
      }),
    ]);
    expect(out.groups.find((g) => g.kind === 'deal')?.items[0]).toMatchObject({ ref: 'D-1' });
    const person = await json<{ groups: Group[] }>(await request('search?q=jonas'));
    expect(person.groups.find((g) => g.kind === 'person')?.items[0]).toMatchObject({
      ref: 'P-1',
      subtitle: 'Head of Engineering · Kestrel Robotics',
    });
  });

  it('answers nothing to a guest', async () => {
    startMockSession(gwen);
    const out = await json<{ groups: Group[] }>(await request('search?q=kestrel'));
    expect(out.groups.filter((g) => ['company', 'person', 'deal'].includes(g.kind))).toEqual([]);
  });
});

describe('signals, revenue and accounts (CC5b P1)', () => {
  interface SignalDto {
    id: string;
    company: { key: string; name: string; stage: string | null };
    source: string;
    text: string;
    acknowledged_at: string | null;
    evidence: { module: string; target: string; label: string } | null;
  }
  interface SignalPageDto {
    items: SignalDto[];
    hidden_count: number;
    next_cursor: string | null;
  }
  const signals = (query = '') => request(`crm/signals${query}`).then(json<SignalPageDto>);
  const count = (query = '') => request(`crm/signals:count${query}`).then(json<{ count: number }>);
  const idOf = async (company: string, source: string): Promise<string> => {
    const page = await signals('?state=all');
    const found = page.items.find((s) => s.company.key === company && s.source === source);
    if (!found) throw new Error(`no ${source} signal for ${company}`);
    return found.id;
  };

  it('lists the new signals of the mockup companies, newest first, with names and evidence', async () => {
    const page = await signals();
    expect(page.items.map((s) => `${s.company.key} ${s.source}`).sort()).toEqual([
      'C-1 web',
      'C-2 product',
      'C-8 product',
    ]);
    expect(page.hidden_count).toBe(0);
    const web = page.items.find((s) => s.company.key === 'C-1');
    expect(web).toMatchObject({
      company: { name: 'Kestrel Robotics', stage: 'inbound' },
      text: 'Pricing page 3× and docs quickstart this week, 3 people',
      acknowledged_at: null,
      evidence: { module: 'web' },
    });
    expect((await count()).count).toBe(3);
    expect((await count('?state=all')).count).toBe(9);
  });

  it('filters by state, company and source, and refuses bad ones', async () => {
    expect((await signals('?state=all&company=C-1')).items).toHaveLength(3);
    expect((await signals('?state=all&source=ab')).items.map((s) => s.company.key)).toEqual([
      'C-8',
      'C-1',
    ]);
    expect((await signals('?source=ab')).items).toEqual([]);
    expect((await signals('?state=all&limit=2')).next_cursor).not.toBeNull();
    expect((await request('crm/signals?state=old')).status).toBe(422);
    expect((await request('crm/signals?source=sms')).status).toBe(422);
  });

  it('keeps revenue signals from viewers without the revenue class, and counts them hidden', async () => {
    startMockSession(tom);
    const page = await signals('?state=all');
    expect(page.items.some((s) => s.source === 'revenue')).toBe(false);
    expect(page.hidden_count).toBe(1);
    expect((await count('?state=all')).count).toBe(8);
  });

  it('acknowledges: the count, the row counts and the card line follow, and a repeat is quiet', async () => {
    const id = await idOf('C-1', 'web');
    const done = await json<SignalDto>(
      await request(`crm/signals/${id}:acknowledge`, 'POST', undefined, key()),
    );
    expect(done.acknowledged_at).not.toBeNull();
    expect((await count()).count).toBe(2);
    const again = await json<SignalDto>(await post(`crm/signals/${id}:acknowledge`));
    expect(again.acknowledged_at).toBe(done.acknowledged_at);
    const row = (
      await json<{ items: { key: string; signals: { new: number; total: number } }[] }>(
        await request('companies?view=all'),
      )
    ).items.find((c) => c.key === 'C-1');
    expect(row?.signals).toEqual({ new: 0, total: 3 });
    expect(
      (await post('crm/signals/0192f3c0-0000-7000-8800-0000000009ff:acknowledge')).status,
    ).toBe(404);
  });

  it('shows the newest new signal on the card, and its revenue for holders', async () => {
    const stage = async (key: string) =>
      (await board()).stages.find((s) => s.key === key)?.cards ?? [];
    const card = (await stage('inbound')).find((c) => c.company === 'C-1') as Card & {
      signal?: { source: string; text: string };
    };
    expect(card.signal).toMatchObject({ source: 'web' });
    const pilot = (await stage('pilot')).find((c) => c.company === 'C-8') as Card & {
      revenue?: { mrr_cents: number; seats: number; currency: string };
      signal?: { source: string };
    };
    expect(pilot.revenue).toEqual({ mrr_cents: 144_000, seats: 24, currency: 'USD' });
    expect(pilot.signal).toMatchObject({ source: 'product' });
    startMockSession(tom);
    const plain = (await stage('pilot')).find((c) => c.company === 'C-8') as Card & {
      revenue?: unknown;
    };
    expect(plain.revenue ?? null).toBeNull();
  });

  it('follows up: sets the next action of the open deal and acknowledges', async () => {
    const id = await idOf('C-2', 'product');
    const done = await json<SignalDto>(
      await post(`crm/signals/${id}:followUp`, {
        kind: 'follow_up',
        due: '2026-11-03',
        request_id: 'r-1',
      }),
    );
    expect(done.acknowledged_at).not.toBeNull();
    const deal = await json<DealDto>(await request('deals/D-2'));
    expect(deal.next_action).toMatchObject({ kind: 'follow_up', due: '2026-11-03' });
    expect((await count()).count).toBe(2);
  });

  it('refuses a follow-up without an open deal with 409 no_open_deal, and leaves the signal new', async () => {
    const id = await idOf('C-11', 'revenue');
    const refused = await post(`crm/signals/${id}:followUp`, {
      kind: 'follow_up',
      due: '2026-11-03',
      request_id: 'r-2',
    });
    expect(refused.status).toBe(409);
    expect(await json<{ reason: string }>(refused)).toMatchObject({ reason: 'no_open_deal' });
    const invalid = await post(`crm/signals/${await idOf('C-1', 'web')}:followUp`, {
      kind: 'call',
      due: '2026-11-03',
      request_id: 'r-3',
    });
    expect(invalid.status).toBe(422);
  });

  it('serves the revenue panel: shown to holders, hidden to others, none elsewhere', async () => {
    const shown = await json<{
      state: string;
      totals: { mrr_cents: number; seats: number; arr_cents: number }[];
      customers: { mrr_cents: number; plan: string; paying_since: string }[];
      movements: unknown[];
    }>(await request('companies/C-11/revenue'));
    expect(shown.state).toBe('shown');
    expect(shown.totals[0]).toMatchObject({ mrr_cents: 750_000, seats: 150 });
    expect(shown.customers[0]).toMatchObject({ plan: 'Team', paying_since: '2026-09-22' });
    expect((await json<{ state: string }>(await request('companies/C-1/revenue'))).state).toBe(
      'none',
    );
    startMockSession(tom);
    expect((await json<{ state: string }>(await request('companies/C-11/revenue'))).state).toBe(
      'hidden',
    );
    expect((await request('companies/C-99/revenue')).status).toBe(404);
  });

  it('gives rows and the company the new fields', async () => {
    const rows = await json<{
      items: {
        key: string;
        revenue: { mrr_cents: number } | null;
        signals: { new: number; total: number };
      }[];
    }>(await request('companies?view=all&limit=50'));
    const of = (key: string) => rows.items.find((r) => r.key === key);
    expect(of('C-8')).toMatchObject({
      signals: { new: 1, total: 3 },
      revenue: { mrr_cents: 144_000 },
    });
    expect(of('C-1')?.signals).toEqual({ new: 1, total: 3 });
    expect(of('C-4')).toMatchObject({ signals: { new: 0, total: 0 } });
    expect(of('C-4')?.revenue ?? null).toBeNull();
    const company = await json<{
      accounts: { account_ref: string; status: string; name: string }[];
      summary: {
        product_active_users_7d: number;
        web_people_7d: number;
        customer_of: string[];
        mrr_cents: number;
      };
    }>(await request('companies/C-8'));
    expect(company.accounts).toEqual([
      expect.objectContaining({ account_ref: 'workspace:northwind', status: 'linked' }),
    ]);
    expect(company.summary).toMatchObject({
      product_active_users_7d: 31,
      web_people_7d: 5,
      mrr_cents: 144_000,
    });
    expect(
      (await json<{ summary: { customer_of: string[] } }>(await request('companies/C-11'))).summary
        .customer_of,
    ).toEqual(['Subscriptions']);
  });

  it('lists, links (moving an account) and unlinks product accounts', async () => {
    const list = await json<{ account_ref: string; status: string }[]>(
      await request('companies/C-8/accounts'),
    );
    expect(list.map((a) => a.account_ref)).toEqual(['workspace:northwind']);
    const linked = await json<{ account_ref: string; status: string; link_source: string }>(
      await post('companies/C-1/accounts', { account_ref: 'workspace:northwind' }),
    );
    expect(linked).toMatchObject({ account_ref: 'workspace:northwind', status: 'linked' });
    expect(await json<unknown[]>(await request('companies/C-8/accounts'))).toEqual([]);
    const gone = await request('companies/C-1/accounts/workspace%3Anorthwind', 'DELETE');
    expect(gone.status).toBe(204);
    expect(
      (await json<{ status: string }[]>(await request('companies/C-1/accounts')))[0]?.status,
    ).toBe('unlinked');
    expect((await post('companies/C-1/accounts', { account_ref: 'nonsense' })).status).toBe(422);
    expect((await request('companies/C-1/accounts/workspace%3Aunknown', 'DELETE')).status).toBe(
      404,
    );
  });
});
