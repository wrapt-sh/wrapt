import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { FIXTURE_COMPANIES } from '@/mocks/crm-fixtures';
import { open, server, setProjectCurrency, setupCrmWorld } from './harness';

setupCrmWorld();

/** The mock pipeline's win probabilities, the ladder of ADR-0111. */
const LADDER: Record<string, number> = { inbound: 10, contacted: 35, demo: 55, pilot: 80 };
const short = (dollars: number) =>
  dollars >= 10_000
    ? `$${(dollars / 1000).toFixed(1).replace(/[.]0$/, '')}k`
    : `$${dollars.toLocaleString('en-US')}`;

const column = (
  key: string,
  name: string,
  kind: 'open' | 'won' | 'lost',
  patch: Record<string, unknown> = {},
) => ({
  key,
  name,
  kind,
  count: 0,
  value_cents: 0,
  cards: [] as unknown[],
  next_cursor: null,
  ...patch,
});

const card = {
  id: '0192f3c0-0000-7000-8000-0000000000aa',
  deal: 'D-90',
  company: 'C-90',
  company_name: 'Larkspur Labs',
  owner_id: null,
  stage: 'inbound',
  status: 'open',
  rank: 'a0',
  stage_entered_at: '2026-10-17T09:00:00.000Z',
  closed_at: null,
  value_cents: 72_000,
  seats: 12,
  use_cases: [],
  existing_customer: false,
  lost_reason: null,
  next_action: null,
  meeting_count: 0,
  task_count: 0,
  version: 1,
};

/** A board with its own totals and unit wording (the project's currency rules, never the pipeline's); the rest of the app stays on the mock. */
function serveBoard(opts: { unit?: [string, string] } = {}): void {
  const [singular, plural] = opts.unit ?? ['seat', 'seats'];
  const stages = [
    column('inbound', 'Inbound', 'open', {
      count: 2,
      value_cents: 510_000,
      total_cents: 510_000,
      weighted_cents: 51_000,
      one_time_cents: 250_000,
      without_value: 1,
      cards: [card],
    }),
    column('demo', 'Demo', 'open', {
      count: 1,
      value_cents: 100_000,
      total_cents: 100_000,
      weighted_cents: 55_000,
    }),
    column('won', 'Won', 'won', {
      count: 4,
      value_cents: 1_080_000,
      total_cents: 1_080_000,
      weighted_cents: 1_080_000,
    }),
    column('lost', 'Lost', 'lost', { count: 1 }),
  ];
  server.use(
    http.get('/api/v1/crm/pipelines/:slug/board', () =>
      HttpResponse.json({
        pipeline: {
          id: '0192f3c0-0000-7000-8000-0000000000bb',
          slug: 'sales',
          name: 'Sales',
          value_mode: 'stripe',
          pricing: {
            mode: 'stripe',
            unit_label: singular,
            unit_label_plural: plural,
            stage_probabilities: { inbound: 10, demo: 55 },
          },
          lost_reasons: [],
          stages: stages.map((s, position) => ({
            id: `0192f3c0-0000-7000-8000-0000000001${String(position)}0`,
            key: s.key,
            kind: s.kind,
            name: s.name,
            position,
          })),
          version: 1,
        },
        stages,
      }),
    ),
  );
}

const region = (name: string) => screen.getByRole('region', { name, hidden: true });

describe('the board header and totals (CP2)', () => {
  it('reads "N open deals · $X/mo · $Y/mo weighted" from the open totals, no one-time part at zero', async () => {
    const live = FIXTURE_COMPANIES.filter((c) => c.stage in LADDER);
    const total = live.reduce((sum, c) => sum + c.seats * 8000, 0);
    const weighted = live.reduce(
      (sum, c) => sum + Math.round((c.seats * 8000 * (LADDER[c.stage] ?? 0)) / 100),
      0,
    );
    await open('/crm');
    const header = await screen.findByText(/^\d+ open deals? · /);
    expect(header).toHaveTextContent(
      `${String(live.length)} open deals · ${short(total / 100)}/mo · ${short(weighted / 100)}/mo weighted`,
    );
    expect(header.textContent).not.toMatch(/one-time|pilot|seat/i);
  });

  it('counts open deals only, in the project currency, with the one-time total when there is one', async () => {
    setProjectCurrency('EUR');
    serveBoard();
    await open('/crm');
    // Inbound 2 + Demo 1 open deals; Won and Lost do not count and never weigh.
    expect(
      await screen.findByText('3 open deals · €6,100/mo · €1,060/mo weighted · €2,500 one-time'),
    ).toBeVisible();
  });

  it('writes the column totals: MRR, win probability, weighted, one-time and the unvalued cards', async () => {
    setProjectCurrency('EUR');
    serveBoard();
    await open('/crm');
    await screen.findByRole('region', { name: 'Inbound' });
    const inbound = within(region('Inbound'));
    expect(inbound.getByText('€5,100/mo')).toBeVisible();
    expect(inbound.getByText('10% win')).toBeVisible();
    expect(inbound.getByText('€510/mo weighted')).toBeVisible();
    expect(inbound.getByText('€2,500 one-time')).toBeVisible();
    expect(inbound.getByText('1 without a value')).toBeVisible();
    const demo = within(region('Demo'));
    expect(demo.getByText('55% win')).toBeVisible();
    expect(demo.getByText('€550/mo weighted')).toBeVisible();
    expect(demo.queryByText(/one-time|without/)).toBeNull();
    expect(within(region('Won')).getByText('Counted in full')).toBeVisible();
    expect(within(region('Lost')).queryByText(/win|weighted|Counted|\/mo/)).toBeNull();
  });

  it('explains the without-a-value count in the total tooltip', async () => {
    serveBoard();
    await open('/crm');
    await screen.findByRole('region', { name: 'Inbound' });
    await userEvent.hover(within(region('Inbound')).getByText('$5,100/mo'));
    expect(await screen.findByRole('tooltip')).toHaveTextContent(
      '$5,100/mo · 1 card without a value',
    );
  });

  it('follows the unit label the pipeline supplies, never a fixed word', async () => {
    serveBoard({ unit: ['licence', 'licences'] });
    await open('/crm');
    const group = await screen.findByRole('group', { name: 'Larkspur Labs' });
    expect(within(group).getByText('12 licences · $720/mo')).toBeVisible();
    expect(screen.getByText(/^3 open deals · /).textContent).not.toMatch(/pilot|seat/i);
    expect(group.textContent).not.toMatch(/pilot|seat/i);
  });

  it('says "1 open deal" for one', async () => {
    server.use(
      http.get('/api/v1/crm/pipelines/:slug/board', () =>
        HttpResponse.json({
          pipeline: {
            id: '0192f3c0-0000-7000-8000-0000000000bb',
            slug: 'sales',
            name: 'Sales',
            value_mode: 'stripe',
            lost_reasons: [],
            stages: [
              {
                id: '0192f3c0-0000-7000-8000-000000000100',
                key: 'inbound',
                kind: 'open',
                name: 'Inbound',
                position: 0,
              },
            ],
            version: 1,
          },
          stages: [
            column('inbound', 'Inbound', 'open', {
              count: 1,
              value_cents: 360_000,
              total_cents: 360_000,
              weighted_cents: 36_000,
            }),
          ],
        }),
      ),
    );
    await open('/crm');
    expect(await screen.findByText('1 open deal · $3,600/mo · $360/mo weighted')).toBeVisible();
  });
});
