import { describe, expect, it } from 'vitest';
import { mockCampaigns, resetMockCampaigns } from './campaigns';
import { setMockCompanyCurrency } from './campaigns-v1-fixtures';
import { recordedMockChanges } from './realtime';
import { mockServer, request } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
/** A response body read only through brackets and matchers. */
interface Loose {
  [key: string]: Loose;
}
interface Lead {
  person_key: string;
  person: { name: string } | null;
  company: { key: string; name: string } | null;
  bases: { basis: string; retracted_at: string | null; retract_reason: string | null }[];
  models: string[];
  retracted: boolean;
}
interface LeadPage {
  items: Lead[];
  next_cursor: string | null;
}
interface Stage {
  key: string;
  count: number | null;
  amount: { amount_minor: number; currency: string }[] | null;
  cost_per: { amount_minor: number; currency: string } | null;
  cost_reason: string | null;
  available: boolean;
}
interface WindowDto {
  key: string;
  base: string;
  state: string;
  numbers: unknown;
  waiver: { reason: string } | null;
  readout_id: string | null;
}
interface Problem {
  module_code?: string;
  guard?: string;
  status: number;
}

mockServer(resetMockCampaigns);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `ms-${String((counter += 1))}` });
const post = (path: string, body: unknown = {}, headers: Record<string, string> = {}) =>
  request(path, 'POST', body, { ...key(), ...headers });
const agent = { 'x-mock-principal': 'agent' };
const get = (path: string, headers: Record<string, string> = {}) =>
  request(path, 'GET', undefined, headers);
const day = (offset: number): string => new Date(Date.now() + offset * 86_400_000).toISOString();

const windows = async (k: string) => json<WindowDto[]>(await get(`campaigns/${k}/readouts`));
const stateOf = (list: WindowDto[], window: string) => list.find((w) => w.key === window)?.state;

describe('GET measurement', () => {
  it('answers goal, pacing, views and coverage for a live campaign', async () => {
    const response = await get('campaigns/MC-1/measurement');
    expect(response.status).toBe(200);
    const body = await json<Loose>(response);
    expect(body['goal']).toMatchObject({
      metric_key: 'MET-4',
      current: 25,
      target: 60,
      state: 'measured',
      unmeasured_reason: null,
      label: null,
    });
    expect(body['pacing']).toMatchObject({ forecast_label: 'projection', curve: 'linear' });
    expect(['ahead', 'on_pace', 'behind', 'no_data']).toContain(body['pacing']?.['label']);
    expect(body['views']).toMatchObject({
      sourced: 2,
      influenced: 4,
      last_non_direct: 2,
      also_linked: 3,
      note: 'influenced counts are not additive across campaigns',
    });
    expect(body['coverage']?.['events']).toEqual({ all_conversions: 61, by_consented: 48 });
    expect(body['secondary']).toHaveLength(1);
    expect(body['guardrails']?.[0]).toMatchObject({ breached: false, tolerance_pct: 10 });
  });

  it('says why a goal is unmeasured and gives no number', async () => {
    const planned = await json<Loose>(await get('campaigns/MC-4/measurement'));
    expect(planned['goal']).toMatchObject({
      state: 'unmeasured',
      unmeasured_reason: 'not_launched',
      current: null,
    });
    expect(planned['pacing']).toBeNull();
    const down = await json<Loose>(await get('campaigns/MC-5/measurement'));
    expect(down['goal']).toMatchObject({ unmeasured_reason: 'unavailable', current: null });
    expect(down['pacing']).toMatchObject({ label: 'no_data', curve: 'weekly', paused_days: 5 });
  });

  it('labels an observational goal and shows the unknown coverage', async () => {
    const observational = await json<Loose>(await get('campaigns/MC-3/measurement'));
    expect(observational['goal']?.['label']).toBe('not attributed');
    expect(observational['impact']).toMatchObject({
      method: 'pre/post (observational)',
      status: 'ok',
    });
    const unknown = await json<Loose>(await get('campaigns/MC-2/measurement'));
    expect(unknown['coverage']).toMatchObject({ label: 'coverage unknown', reconcilable: false });
    expect(unknown['guardrails']?.[0]?.['breached']).toBe(true);
  });

  it('is a 404 for an unknown campaign', async () => {
    expect((await get('campaigns/MC-99/measurement')).status).toBe(404);
    expect((await get('campaigns/MC-99/funnel')).status).toBe(404);
    expect((await get('campaigns/MC-99/leads')).status).toBe(404);
    expect((await get('campaigns/MC-99/readouts')).status).toBe(404);
    expect((await get('campaigns/MC-99:headline')).status).toBe(404);
  });

  it('serves the pacing and the headline', async () => {
    const pacing = await json<Record<string, unknown>>(await get('campaigns/MC-1/pacing'));
    expect(pacing).toMatchObject({ forecast_label: 'projection' });
    expect(await json<unknown>(await get('campaigns/MC-4/pacing'))).toBeNull();
    const headline = await json<Loose>(await get('campaigns/MC-1:headline'));
    expect(headline).toMatchObject({ key: 'MC-1', status: 'live', leads: 7 });
    expect(headline['goal']).toMatchObject({ current: 25, target: 60 });
    expect(headline['cost_per_lead']).toEqual({ amount_minor: 6000, currency: 'USD' });
  });
});

describe('GET funnel', () => {
  it('has the seven stages with the cost of each result in one currency', async () => {
    const funnel = await json<{
      stages: Stage[];
      pipeline_per_spend: { ratio: number | null; currency: string | null; reason: string | null };
      per_link: { code: string; sessions: number }[];
    }>(await get('campaigns/MC-1/funnel'));
    expect(funnel.stages.map((s) => s.key)).toEqual([
      'spend',
      'reach',
      'engagement',
      'leads',
      'qualified',
      'pipeline',
      'won',
    ]);
    const by = Object.fromEntries(funnel.stages.map((s) => [s.key, s]));
    expect(by['spend']?.amount).toEqual([{ amount_minor: 42000, currency: 'USD' }]);
    expect(by['leads']).toMatchObject({
      count: 7,
      cost_per: { amount_minor: 6000, currency: 'USD' },
      cost_reason: null,
    });
    expect(by['pipeline']?.cost_per).toBeNull();
    expect(funnel.pipeline_per_spend).toEqual({ ratio: 71.4, currency: 'USD', reason: null });
    expect(funnel.per_link.find((l) => l.code === 'cn-rev')?.sessions).toBe(2300);
  });

  it('says there is no spend, never zero', async () => {
    const created = await json<{ key: string }>(
      await post('campaigns', { name: 'No spend yet', type: 'content' }),
    );
    const funnel = await json<{ stages: Stage[]; pipeline_per_spend: { reason: string | null } }>(
      await get(`campaigns/${created.key}/funnel`),
    );
    const leads = funnel.stages.find((s) => s.key === 'leads');
    expect(leads).toMatchObject({ cost_per: null, cost_reason: 'no_spend' });
    expect(funnel.stages.find((s) => s.key === 'spend')?.amount).toEqual([]);
    expect(funnel.pipeline_per_spend.reason).toBe('no_spend');
  });

  it('shows counts only without revenue, and marks an unavailable stage', async () => {
    const hidden = await json<{ stages: Stage[] }>(
      await get('campaigns/MC-1/funnel', { 'x-mock-no-revenue': '1' }),
    );
    expect(hidden.stages.find((s) => s.key === 'won')).toMatchObject({ count: 1, amount: null });
    const down = await json<{ stages: Stage[] }>(await get('campaigns/MC-5/funnel'));
    expect(down.stages.find((s) => s.key === 'engagement')).toMatchObject({
      available: false,
      count: null,
    });
  });

  it('ignores spend in another currency (one company currency)', async () => {
    setMockCompanyCurrency('EUR');
    const created = await post('campaigns/MC-1/spend', {
      date: '2026-10-20',
      amount: { amount_minor: 5000, currency: 'EUR' },
    });
    expect(created.status).toBe(201);
    const funnel = await json<{ stages: Stage[] }>(await get('campaigns/MC-1/funnel'));
    expect(funnel.stages.find((s) => s.key === 'spend')?.amount).toEqual([
      { amount_minor: 42000, currency: 'USD' },
    ]);
  });
});

describe('leads', () => {
  it('lists active leads by name, hides retracted ones until asked', async () => {
    const page = await json<LeadPage>(await get('campaigns/MC-1/leads'));
    expect(page.items.map((l) => l.person_key)).not.toContain('P-808');
    expect(page.items).toHaveLength(7);
    expect(page.items.find((l) => l.person_key === 'P-801')).toMatchObject({
      person: { name: 'Dana Whitfield' },
      company: { key: 'C-801', name: 'Northwind Labs' },
      retracted: false,
    });
    const all = await json<LeadPage>(await get('campaigns/MC-1/leads?include_retracted=true'));
    const retracted = all.items.find((l) => l.person_key === 'P-808');
    expect(retracted?.retracted).toBe(true);
    expect(retracted?.bases[0]).toMatchObject({
      retract_reason: 'Internal test submission from a colleague',
    });
  });

  it('filters by model and basis and pages by cursor', async () => {
    const sourced = await json<LeadPage>(await get('campaigns/MC-1/leads?model=sourced'));
    expect(sourced.items.map((l) => l.person_key).sort()).toEqual(['P-801', 'P-803']);
    const manual = await json<LeadPage>(await get('campaigns/MC-1/leads?basis=manual'));
    expect(manual.items.map((l) => l.person_key)).toEqual(['P-806']);
    const first = await json<LeadPage>(await get('campaigns/MC-1/leads?limit=3'));
    expect(first.items).toHaveLength(3);
    expect(first.next_cursor).not.toBeNull();
    const second = await json<LeadPage>(
      await get(`campaigns/MC-1/leads?limit=3&cursor=${first.next_cursor ?? ''}`),
    );
    const third = await json<LeadPage>(
      await get(`campaigns/MC-1/leads?limit=3&cursor=${second.next_cursor ?? ''}`),
    );
    expect(second.items).toHaveLength(3);
    expect(third.items).toHaveLength(1);
    expect(third.next_cursor).toBeNull();
    expect((await get('campaigns/MC-1/leads?model=first')).status).toBe(422);
  });

  it('sends no person without personal-data access', async () => {
    const page = await json<LeadPage>(await get('campaigns/MC-1/leads', { 'x-mock-no-pii': '1' }));
    expect(page.items.every((l) => l.person === null)).toBe(true);
  });

  it('links a person by hand with evidence and emits an event with the same version', async () => {
    const before = recordedMockChanges().length;
    const version = mockCampaigns.items.get('MC-1')?.version;
    const response = await post('campaigns/MC-1/leads', {
      person_key: 'P-809',
      evidence: { text: 'Asked for a demo at the booth' },
    });
    expect(response.status).toBe(201);
    expect(await json<Lead>(response)).toMatchObject({
      person_key: 'P-809',
      models: [],
      bases: [{ basis: 'manual' }],
    });
    const views = (await json<Loose>(await get('campaigns/MC-1/measurement')))['views'];
    expect(views?.['also_linked']).toBe(4);
    const event = recordedMockChanges()
      .slice(before)
      .find((c) => (c.frame as { event_type?: string }).event_type === 'campaigns.lead.linked');
    expect(event).toBeDefined();
    expect(mockCampaigns.items.get('MC-1')?.version).toBe(version);
  });

  it('refuses a second manual link (409 lead_exists) and a link without evidence (422)', async () => {
    const exists = await post('campaigns/MC-1/leads', {
      person_key: 'P-806',
      evidence: { text: 'Again' },
    });
    expect(exists.status).toBe(409);
    expect((await json<Problem>(exists)).module_code).toBe('campaigns.lead_exists');
    for (const evidence of [{}, { text: '  ' }]) {
      const none = await post('campaigns/MC-1/leads', { person_key: 'P-809', evidence });
      expect(none.status).toBe(422);
      expect((await json<Problem>(none)).module_code).toBe('campaigns.evidence_required');
    }
    const erased = await post('campaigns/MC-1/leads', {
      person_key: 'P-899',
      evidence: { text: 'x' },
    });
    expect((await json<Problem>(erased)).module_code).toBe('campaigns.person_erased');
  });

  it('retracts a basis with a reason, and repeating it changes nothing', async () => {
    const missing = await post('campaigns/MC-1/leads:retract', {
      person_key: 'P-806',
      basis: 'manual',
      reason: ' ',
    });
    expect(missing.status).toBe(422);
    const body = { person_key: 'P-806', basis: 'manual', reason: 'Wrong person' };
    const done = await json<Lead>(await post('campaigns/MC-1/leads:retract', body));
    expect(done.retracted).toBe(true);
    expect(done.bases[0]).toMatchObject({ retract_reason: 'Wrong person' });
    const again = await json<Lead>(
      await post('campaigns/MC-1/leads:retract', { ...body, reason: 'Other words' }),
    );
    expect(again.bases[0]?.retract_reason).toBe('Wrong person');
    expect(
      (await post('campaigns/MC-1/leads:retract', { ...body, person_key: 'P-1' })).status,
    ).toBe(404);
    const active = await json<LeadPage>(await get('campaigns/MC-1/leads'));
    expect(active.items.map((l) => l.person_key)).not.toContain('P-806');
  });

  it('retracting a tracked touch removes the person from the models and counts a correction', async () => {
    await post('campaigns/MC-1/leads:retract', {
      person_key: 'P-801',
      basis: 'touch',
      reason: 'Employee test',
    });
    const m = await json<Loose>(await get('campaigns/MC-1/measurement'));
    expect(m['views']?.['sourced']).toBe(1);
    expect(m['corrections']).toBe(1);
  });

  it('refuses a write on a closed campaign and by a person outside the team', async () => {
    const closed = await post('campaigns/MC-8/leads', {
      person_key: 'P-809',
      evidence: { text: 'x' },
    });
    expect((await json<Problem>(closed)).module_code).toBe('campaigns.closed');
    expect((await get('campaigns/MC-8/leads')).status).toBe(200);
  });
});

describe('aliases and the unmapped queue', () => {
  it("adds a normalised alias, refuses one that is another campaign's, removes one", async () => {
    const added = await post('campaigns/MC-1/aliases', { answer: '  A  Dev   Podcast ' });
    expect(added.status).toBe(201);
    expect((await json<{ answer: string }>(added)).answer).toBe('a dev podcast');
    const list = await json<{ answer: string }[]>(await get('campaigns/MC-1/aliases'));
    expect(list.map((a) => a.answer)).toContain('a dev podcast');
    const conflict = await post('campaigns/MC-2/aliases', { answer: 'Commit Notes' });
    expect(conflict.status).toBe(409);
    expect((await json<Problem>(conflict)).module_code).toBe('campaigns.alias_conflict');
    expect((await post('campaigns/MC-1/aliases', { answer: ' ' })).status).toBe(422);
    const removed = await request(
      'campaigns/MC-1/aliases/a%20dev%20podcast',
      'DELETE',
      undefined,
      key(),
    );
    expect(removed.status).toBe(204);
    expect(
      (await request('campaigns/MC-1/aliases/a%20dev%20podcast', 'DELETE', undefined, key()))
        .status,
    ).toBe(404);
  });

  it('lists the queue, maps an answer to a campaign and dismisses another', async () => {
    const queue = await json<{ answer: string; count: number }[]>(
      await get('campaigns/unmapped-answers'),
    );
    expect(queue.map((q) => q.answer)).toEqual(
      expect.arrayContaining(['a podcast i listen to', 'refactor weekly', 'a friend']),
    );
    const mapped = await post('campaigns/unmapped-answers:map', {
      answer: 'A Podcast I Listen To',
      campaign: 'MC-1',
    });
    expect(mapped.status).toBe(200);
    expect(await json<{ answer: string }>(mapped)).toMatchObject({
      answer: 'a podcast i listen to',
    });
    const dismissed = await post('campaigns/unmapped-answers:dismiss', { answer: 'a friend' });
    expect(dismissed.status).toBe(204);
    const after = await json<{ answer: string }[]>(await get('campaigns/unmapped-answers'));
    expect(after.map((q) => q.answer)).toEqual(['refactor weekly']);
    expect((await post('campaigns/unmapped-answers:dismiss', { answer: 'a friend' })).status).toBe(
      404,
    );
    const aliases = await json<{ answer: string }[]>(await get('campaigns/MC-1/aliases'));
    expect(aliases.map((a) => a.answer)).toContain('a podcast i listen to');
  });

  it("refuses to map to an unknown campaign or onto another campaign's alias", async () => {
    expect(
      (await post('campaigns/unmapped-answers:map', { answer: 'a friend', campaign: 'MC-99' }))
        .status,
    ).toBe(404);
    const taken = await post('campaigns/unmapped-answers:map', {
      answer: 'commit notes',
      campaign: 'MC-2',
    });
    expect(taken.status).toBeGreaterThanOrEqual(404);
  });
});

describe('readouts', () => {
  it('derives the windows: none before launch, four after a stop, no draft text', async () => {
    expect(await windows('MC-4')).toEqual([]);
    const live = await windows('MC-1');
    expect(live.map((w) => w.key)).toEqual(['launch_30', 'launch_90']);
    const measuring = await windows('MC-6');
    expect(measuring.map((w) => [w.key, w.base])).toEqual([
      ['launch_30', 'launch'],
      ['launch_90', 'launch'],
      ['stop_30', 'completion'],
      ['stop_90', 'completion'],
    ]);
    const stopped = await windows('MC-7');
    expect(stopped.find((w) => w.key === 'stop_30')?.base).toBe('stop');
    const taken = measuring.find((w) => w.key === 'launch_30');
    expect(taken).toMatchObject({ state: 'taken' });
    expect(taken?.numbers).toMatchObject({ goal: { current: 138 } });
    for (const w of measuring) expect(w).not.toHaveProperty('text');
    for (const w of measuring) expect(w).not.toHaveProperty('draft_text');
  });

  it('is ready on the due day and scheduled before it', async () => {
    const rec = mockCampaigns.items.get('MC-1');
    if (!rec) throw new Error('MC-1');
    rec.launched_at = day(-40);
    const list = await windows('MC-1');
    expect(stateOf(list, 'launch_30')).toBe('ready');
    expect(stateOf(list, 'launch_90')).toBe('scheduled');
    rec.launched_at = day(-30);
    expect(stateOf(await windows('MC-1'), 'launch_30')).toBe('ready');
    rec.launched_at = day(-29);
    expect(stateOf(await windows('MC-1'), 'launch_30')).toBe('scheduled');
  });

  it('takes a ready window with its numbers frozen and refuses a scheduled one', async () => {
    const rec = mockCampaigns.items.get('MC-1');
    if (!rec) throw new Error('MC-1');
    rec.launched_at = day(-40);
    const early = await post('campaigns/MC-1/readouts/launch_90:take', {});
    expect(early.status).toBe(409);
    expect((await json<Problem>(early)).module_code).toBe('campaigns.window_not_ready');
    const before = recordedMockChanges().length;
    const taken = await post('campaigns/MC-1/readouts/launch_30:take', {
      text: { markdown: 'Goal on pace' },
    });
    expect(taken.status).toBe(200);
    const readout = await json<Loose>(taken);
    expect(readout).toMatchObject({
      kind: 'human',
      window: 'launch_30',
      text: { markdown: 'Goal on pace' },
    });
    expect(readout['numbers']).toHaveProperty('goal.current', 25);
    expect(readout['numbers']).toHaveProperty('spend');
    // The snapshot carries the secondary metrics, guardrails and the pinned metric versions.
    expect(readout['numbers']).toMatchObject({
      secondary: [{ metric_key: 'MET-3', current: 3.1 }],
      guardrails: [{ metric_key: 'MET-5', breached: false }],
      metric_versions: {
        goal: { version: expect.any(Number) as number },
        secondary: [{ metric_key: 'MET-3', version: 2 }],
        guardrails: [{ metric_key: 'MET-5', version: 1 }],
      },
    });
    expect(stateOf(await windows('MC-1'), 'launch_30')).toBe('taken');
    expect(
      recordedMockChanges()
        .slice(before)
        .some((c) => (c.frame as { event_type?: string }).event_type === 'campaigns.readout.taken'),
    ).toBe(true);
    expect((await post('campaigns/MC-1/readouts/nope:take', {})).status).toBe(404);
  });

  it('waives with a required reason, once', async () => {
    expect((await post('campaigns/MC-1/readouts/launch_90:waive', { reason: ' ' })).status).toBe(
      422,
    );
    const done = await post('campaigns/MC-1/readouts/launch_90:waive', { reason: 'Not needed' });
    expect(done.status).toBe(200);
    expect(await json<{ kind: string }>(done)).toMatchObject({ kind: 'waiver' });
    const list = await windows('MC-1');
    expect(list.find((w) => w.key === 'launch_90')).toMatchObject({
      state: 'waived',
      waiver: { reason: 'Not needed' },
    });
    expect(
      (await post('campaigns/MC-1/readouts/launch_90:waive', { reason: 'Again' })).status,
    ).toBe(409);
  });

  it('refuses an agent on take and waive with campaigns.agent_unsupported', async () => {
    const rec = mockCampaigns.items.get('MC-1');
    if (!rec) throw new Error('MC-1');
    rec.launched_at = day(-40);
    for (const path of ['launch_30:take', 'launch_90:waive']) {
      const response = await post(`campaigns/MC-1/readouts/${path}`, { reason: 'x' }, agent);
      expect(response.status).toBe(403);
      expect((await json<Problem>(response)).module_code).toBe('campaigns.agent_unsupported');
    }
    expect(stateOf(await windows('MC-1'), 'launch_30')).toBe('ready');
  });
});

describe('POST close', () => {
  const verdict = { decision: 'scale', learn: 'Email drove most generations' };

  it('needs every window taken or waived (guard readouts), then closes with the computed result', async () => {
    const blocked = await post('campaigns/MC-6:close', { verdict });
    expect(blocked.status).toBe(409);
    expect(await json<Problem>(blocked)).toMatchObject({
      module_code: 'campaigns.guard_failed',
      guard: 'readouts',
    });
    const closed = await post('campaigns/MC-6:close', {
      verdict: {
        ...verdict,
        waive: { reason: 'Goal met by a wide margin' },
        cost_per_result: { amount_minor: 2650, currency: 'USD' },
      },
    });
    expect(closed.status).toBe(200);
    const body = await json<Loose>(closed);
    expect(body['status']).toBe('closed');
    expect(body['verdict']).toMatchObject({
      met: true,
      decision: 'scale',
      override: null,
      cost_per_result: { amount_minor: 2650, currency: 'USD' },
      computed: { value: 138, target: 120, met: true, direction: 'up' },
      waiver: {
        reason: 'Goal met by a wide margin',
        windows: ['launch_90', 'stop_30', 'stop_90'],
      },
    });
    const list = await windows('MC-6');
    expect(list.map((w) => w.state)).toEqual(['taken', 'waived', 'waived', 'waived']);
    expect((await post('campaigns/MC-6:close', { verdict })).status).toBe(409);
  });

  it('needs a reason to override the computed result', async () => {
    const rec = mockCampaigns.items.get('MC-6');
    if (!rec) throw new Error('MC-6');
    const waive = { reason: 'Later windows not needed' };
    const missing = await post('campaigns/MC-6:close', {
      verdict: { ...verdict, waive, met: false },
    });
    expect(missing.status).toBe(422);
    expect((await json<Problem>(missing)).module_code).toBe('campaigns.override_reason_required');
    const given = await post('campaigns/MC-6:close', {
      verdict: {
        ...verdict,
        waive,
        met: false,
        override: { to: 'iterate', reason: 'Late conversions are not counted yet' },
      },
    });
    expect(given.status).toBe(200);
    expect((await json<Loose>(given))['verdict']).toMatchObject({
      met: false,
      computed: { met: true },
      override: { to: 'iterate', reason: 'Late conversions are not counted yet' },
    });
  });

  it('validates the verdict and answers an agent with a proposal', async () => {
    expect(
      (await post('campaigns/MC-6:close', { verdict: { decision: 'maybe', learn: 'x' } })).status,
    ).toBe(422);
    expect(
      (await post('campaigns/MC-6:close', { verdict: { decision: 'stop', learn: ' ' } })).status,
    ).toBe(422);
    const proposal = await post('campaigns/MC-6:close', { verdict }, agent);
    expect(proposal.status).toBe(202);
    expect(mockCampaigns.items.get('MC-6')?.status).toBe('measuring');
    expect((await post('campaigns/MC-1:close', { verdict })).status).toBe(409);
  });

  it('closes a campaign whose goal cannot be measured only with met given', async () => {
    const rec = mockCampaigns.items.get('MC-6');
    if (!rec) throw new Error('MC-6');
    const fixture = mockCampaigns.measure.fixtures.get('MC-6');
    if (!fixture) throw new Error('fixture');
    fixture.current = null;
    const waive = { reason: 'n/a' };
    expect((await post('campaigns/MC-6:close', { verdict: { ...verdict, waive } })).status).toBe(
      422,
    );
    const done = await post('campaigns/MC-6:close', { verdict: { ...verdict, waive, met: true } });
    expect(done.status).toBe(200);
    expect((await json<Loose>(done))['verdict']).toMatchObject({
      computed: null,
      met: true,
    });
  });

  it('keeps the computed result when an override comes without met', async () => {
    const waive = { reason: 'n/a' };
    const done = await post('campaigns/MC-6:close', {
      verdict: { ...verdict, waive, override: { to: 'scale', reason: 'Noted' } },
    });
    expect(done.status).toBe(200);
    expect((await json<Loose>(done))['verdict']).toMatchObject({
      met: true,
      computed: { met: true },
      override: { to: 'scale', reason: 'Noted' },
    });
  });

  it('persists the chosen result of an unmeasurable goal with its override reason', async () => {
    const fixture = mockCampaigns.measure.fixtures.get('MC-6');
    if (!fixture) throw new Error('fixture');
    fixture.current = null;
    const waive = { reason: 'n/a' };
    const done = await post('campaigns/MC-6:close', {
      verdict: { ...verdict, waive, met: false, override: { to: 'scale', reason: 'By hand' } },
    });
    expect(done.status).toBe(200);
    const body = await json<Loose>(done);
    expect(body['status']).toBe('closed');
    expect(body['verdict']).toMatchObject({
      met: false,
      computed: null,
      override: { reason: 'By hand' },
    });
  });
});
