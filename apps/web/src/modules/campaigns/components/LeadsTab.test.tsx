import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { invalidateQueries } from '@/shell/sdk';
import { leadsQuery, type LeadsParams } from '../api';
import type { Measurement } from '../types';
import { basis, BASE, emptyWorld, lead, measurement, serveLeads } from './lead-test-kit';
import {
  installServer,
  lastSearch,
  makeCampaign,
  renderWithQuery,
  requestsTo,
  respondWith,
} from './test-kit';

const search = vi.hoisted((): { value: Record<string, unknown> } => ({ value: {} }));

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return {
    ...kit.routerMock(await importOriginal<Record<string, unknown>>()),
    useSearch: () => search.value,
  };
});

const { LeadsTab } = await import('./LeadsTab');

installServer();
afterEach(() => {
  cleanup();
  search.value = {};
});

const campaign = makeCampaign('MC-1');

function open(world = emptyWorld(), editable = true) {
  respondWith((request) => serveLeads(world, request) ?? { status: 404, body: {} });
  return renderWithQuery(<LeadsTab campaign={campaign} editable={editable} />);
}

describe('Leads tab model switch', () => {
  it('shows the counts of Measurement.views on the switch and asks for the sourced list', async () => {
    const world = emptyWorld();
    world.byModel.sourced = [[lead('P-1', 'Dana Whitfield')]];
    open(world);
    const group = screen.getByRole('group', { name: 'Attribution model' });
    expect(
      await within(group).findByRole('button', { name: /Sourced \(first touch\) · 5/ }),
    ).toBeTruthy();
    expect(
      within(group).getByRole('button', { name: /Influenced \(any touch\) · 8/ }),
    ).toBeTruthy();
    expect(within(group).getByRole('button', { name: /Last non-direct · 3/ })).toBeTruthy();
    expect(
      within(group)
        .getByRole('button', { name: /Sourced/ })
        .getAttribute('aria-pressed'),
    ).toBe('true');
    expect(await screen.findByText('Dana Whitfield')).toBeTruthy();
    const modelReads = requestsTo('GET', `${BASE}/leads`).filter((r) => r.params.has('model'));
    expect(modelReads[0]?.params.get('model')).toBe('sourced');
  });

  it('writes ?model= when another model is chosen, and clears it for sourced', async () => {
    open();
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: /Influenced \(any touch/ }));
    expect(lastSearch({ tab: 'leads' })).toEqual({ tab: 'leads', model: 'influenced' });
    await user.click(screen.getByRole('button', { name: /Sourced/ }));
    expect(lastSearch({ tab: 'leads', model: 'influenced' })).toEqual({ tab: 'leads' });
  });

  it('lists the model the URL names', async () => {
    search.value = { model: 'last_non_direct' };
    const world = emptyWorld();
    world.byModel.last_non_direct = [
      [lead('P-2', 'Marta Okafor', { models: ['influenced', 'last_non_direct'] })],
    ];
    open(world);
    expect(await screen.findByText('Marta Okafor')).toBeTruthy();
    const modelReads = requestsTo('GET', `${BASE}/leads`).filter((r) => r.params.has('model'));
    expect(modelReads.every((r) => r.params.get('model') === 'last_non_direct')).toBe(true);
    expect(
      screen.getByRole('button', { name: /Last non-direct · 3/ }).getAttribute('aria-pressed'),
    ).toBe('true');
    expect(screen.getByText('Influenced · Last non-direct')).toBeTruthy();
  });

  it('says that influenced is not additive across campaigns', async () => {
    open();
    expect(await screen.findByText(/Influenced is not additive across campaigns/)).toBeTruthy();
  });
});

describe('Leads list', () => {
  it('shows "Person (hidden)" when the API sends no person, and never a key', async () => {
    const world = emptyWorld();
    world.byModel.sourced = [[lead('P-41', null)]];
    open(world);
    expect(await screen.findByText('Person (hidden)')).toBeTruthy();
    expect(screen.queryByText('P-41')).toBeNull();
  });

  it('loads more by the cursor and keeps the first page', async () => {
    const world = emptyWorld();
    world.byModel.sourced = [[lead('P-1', 'Dana Whitfield')], [lead('P-2', 'Marta Okafor')]];
    open(world);
    const user = userEvent.setup();
    await screen.findByText('Dana Whitfield');
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    expect(await screen.findByText('Marta Okafor')).toBeTruthy();
    expect(screen.getByText('Dana Whitfield')).toBeTruthy();
    const cursors = requestsTo('GET', `${BASE}/leads`)
      .filter((r) => r.params.has('model'))
      .map((r) => r.params.get('cursor'));
    expect(cursors).toContain('c1');
    expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('lists people linked by other bases apart, with a struck-through retracted basis', async () => {
    const world = emptyWorld();
    world.all = [
      [
        lead('P-3', 'Ravi Menon', {
          bases: [
            basis('manual', {
              evidence: { text: 'Asked about pricing at the meetup', quote: null, url: null },
            }),
            basis('self_reported', {
              retracted_at: '2026-10-20T08:00:00Z',
              retract_reason: 'Internal test submission',
            }),
          ],
          models: [],
        }),
        lead('P-4', 'Tracked Only'),
      ],
    ];
    open(world);
    const also = within(await screen.findByRole('table', { name: 'Also linked' }));
    expect(await also.findByText('Ravi Menon')).toBeTruthy();
    expect(also.queryByText('Tracked Only')).toBeNull();
    expect(also.getByText('Asked about pricing at the meetup')).toBeTruthy();
    const struck = also.getByText('Self-reported');
    expect(struck.className).toContain('line-through');
    expect(struck.getAttribute('title')).toBe('Retracted: Internal test submission');
    expect(await screen.findByText(/1 correction applied: Ravi Menon/)).toBeTruthy();
  });
});

describe('Influenced label', () => {
  it('names the lookback of the goal, and omits it when there is no goal', async () => {
    const world = emptyWorld();
    world.measurement = measurement({
      goal: { lookback_days: 60 } as unknown as Measurement['goal'],
    });
    open(world);
    const group = screen.getByRole('group', { name: 'Attribution model' });
    expect(
      await within(group).findByRole('button', {
        name: /Influenced \(any touch in 60 days\) · 8/,
      }),
    ).toBeTruthy();
    expect(within(group).queryByRole('button', { name: /in 90 days/ })).toBeNull();
  });
});

describe('Coverage copy', () => {
  it('shows the label as it is and unknown – no consent for conversions without consent', async () => {
    const world = emptyWorld();
    world.measurement = measurement({
      coverage: {
        events: { all_conversions: 61, by_consented: 48 },
        persons: { attributed_elsewhere: 0, attributed_here: 25, converted_no_tracked_touch: 14 },
        label: 'coverage unknown',
        reconcilable: false,
      },
    });
    open(world);
    expect(await screen.findByText(/coverage unknown\./)).toBeTruthy();
    expect(
      screen.getByText(/13 conversion events without consent: unknown – no consent\./),
    ).toBeTruthy();
    expect(
      screen.getByText(/14 without a tracked touch, 2 visitors without a CRM person/),
    ).toBeTruthy();
  });

  it('does not mention consent when every conversion has it', async () => {
    open();
    await screen.findByText(/Conversions not attributable/);
    expect(screen.queryByText(/unknown – no consent/)).toBeNull();
  });
});

describe('Leads tab for a reader', () => {
  it('disables the manual link and the retract buttons with the reason', async () => {
    const world = emptyWorld();
    world.byModel.sourced = [[lead('P-1', 'Dana Whitfield')]];
    open(world, false);
    await screen.findByText('Dana Whitfield');
    const link = screen.getByRole('button', { name: /Link a person/ });
    expect((link as HTMLButtonElement).disabled).toBe(true);
    expect(link.getAttribute('title')).toBe('You can view this campaign but not change it.');
    const retract = screen.getByRole('button', {
      name: /Retract the tracked touch link of Dana Whitfield/,
    });
    expect((retract as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByText('Unmapped answers')).toBeNull();
  });
});

describe('Retract from the list', () => {
  it('opens the dialog for the row, needs a reason and posts it', async () => {
    const world = emptyWorld();
    world.byModel.sourced = [[lead('P-1', 'Dana Whitfield')]];
    respondWith((request) => {
      if (request.method === 'POST' && request.path === `${BASE}/leads:retract`)
        return { body: lead('P-1', 'Dana Whitfield') };
      return serveLeads(world, request) ?? { status: 404, body: {} };
    });
    renderWithQuery(<LeadsTab campaign={campaign} editable />);
    const user = userEvent.setup();
    await user.click(
      await screen.findByRole('button', {
        name: /Retract the tracked touch link of Dana Whitfield/,
      }),
    );
    const dialog = within(await screen.findByRole('dialog'));
    expect(dialog.getByRole<HTMLButtonElement>('button', { name: 'Retract' }).disabled).toBe(true);
    await user.type(dialog.getByRole('textbox', { name: /Reason/ }), 'Internal test submission');
    await user.click(dialog.getByRole('button', { name: 'Retract' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/leads:retract`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/leads:retract`)[0]?.body).toEqual({
      person_key: 'P-1',
      basis: 'touch',
      reason: 'Internal test submission',
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('Import attendees button', () => {
  const importButton = () =>
    screen.queryByRole<HTMLButtonElement>('button', { name: /Import attendees/ });

  function openFor(over: Parameters<typeof makeCampaign>[1], editable = true) {
    respondWith((request) => serveLeads(emptyWorld(), request) ?? { status: 404, body: {} });
    return renderWithQuery(<LeadsTab campaign={makeCampaign('MC-1', over)} editable={editable} />);
  }

  it('is offered on webinar and event campaigns only', async () => {
    openFor({ type: 'webinar' });
    expect(importButton()?.disabled).toBe(false);
    cleanup();
    openFor({ type: 'event' });
    expect(importButton()).not.toBeNull();
    cleanup();
    openFor({ type: 'paid_ads' });
    await screen.findByRole('button', { name: /Link a person/ });
    expect(importButton()).toBeNull();
  });

  it('is hidden for a closed campaign', async () => {
    openFor({ type: 'webinar', status: 'closed' });
    await screen.findByRole('button', { name: /Link a person/ });
    expect(importButton()).toBeNull();
  });

  it('is disabled with the reason for a reader', () => {
    openFor({ type: 'webinar' }, false);
    expect(importButton()?.disabled).toBe(true);
    expect(importButton()?.getAttribute('title')).toBe(
      'You can view this campaign but not change it.',
    );
  });

  it('opens the dialog, and the leads are invalidated after the confirmed import', async () => {
    const world = emptyWorld();
    respondWith((request) => {
      if (request.method === 'POST' && request.path === `${BASE}/attendees:import`) {
        const dry = (request.body as { dry_run: boolean }).dry_run;
        return {
          body: {
            dry_run: dry,
            rows: 1,
            linked: [{ row: 1, person_key: 'P-801', name: 'Dana Whitfield' }],
            already_linked: [],
            suggested: [],
            invalid: [],
            erased: 0,
          },
        };
      }
      return serveLeads(world, request) ?? { status: 404, body: {} };
    });
    renderWithQuery(<LeadsTab campaign={makeCampaign('MC-1', { type: 'event' })} editable />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: /Import attendees/ }));
    const dialog = within(await screen.findByRole('dialog'));
    await user.upload(
      dialog.getByLabelText('CSV file'),
      new File(['email,name\ndana@attendees.example,Dana Whitfield\n'], 'g.csv', {
        type: 'text/csv',
      }),
    );
    await user.type(await dialog.findByRole('textbox', { name: /Source label/ }), 'Oct event');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    const confirm = await dialog.findByRole('button', { name: 'Link 1 person' });
    vi.mocked(invalidateQueries).mockClear();
    await user.click(confirm);
    await dialog.findByText('Import finished');
    // `invalidateQueries` is a spy here (the shell's query client is not mounted), so the proof
    // is that the filter it received selects this campaign's lead reads and no other's.
    await waitFor(() => {
      expect(invalidateQueries).toHaveBeenCalled();
    });
    type Filters = { predicate?: (q: { queryKey: readonly unknown[] }) => boolean };
    const filters = vi.mocked(invalidateQueries).mock.calls.map((call) => call[0] as Filters);
    const matches = (key: string, params: LeadsParams): boolean =>
      filters.some((f) => f.predicate?.({ queryKey: leadsQuery(key, params).queryKey }) === true);
    expect(matches('MC-1', { model: 'sourced', limit: 25 })).toBe(true);
    expect(matches('MC-1', { include_retracted: true })).toBe(true);
    expect(matches('MC-2', { model: 'sourced' })).toBe(false);
  });
});
