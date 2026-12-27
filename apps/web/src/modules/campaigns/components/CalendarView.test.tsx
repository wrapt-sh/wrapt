import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { defaultRange, todayOf } from '../calendar-model';
import type { CampaignsSearch } from '../search-params';
import type { Calendar, CalendarItem } from '../types';
import { installServer, renderWithQuery, requestsTo, respondWith, runAxe } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { CalendarView } = await import('./CalendarView');

installServer();
afterEach(cleanup);

const PATH = '/api/v1/campaigns/calendar';
const SOFIA = { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' };
const RANGE = { from: '2026-10-01', to: '2026-12-31' };

const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...RANGE, ...over });

const item = (key: string, over: Partial<CalendarItem> = {}): CalendarItem => ({
  key,
  name: `Campaign ${key}`,
  type: 'paid_ads',
  status: 'live',
  owner: SOFIA,
  start: '2026-10-06',
  end: '2026-11-20',
  markers: [],
  pins: [],
  ...over,
});

const calendar = (items: CalendarItem[], over: Partial<Calendar> = {}): Calendar => ({
  ...RANGE,
  today: '2026-11-02',
  items,
  undated: 0,
  ...over,
});

const serve = (items: CalendarItem[], over: Partial<Calendar> = {}) => {
  respondWith(() => ({ body: calendar(items, over) }));
};

describe('requests', () => {
  it('asks for the URL range with the server filters as repeated parameters', async () => {
    serve([item('MC-1')]);
    renderWithQuery(
      <CalendarView
        search={search({ status: 'live,paused', type: 'webinar', owner: 'u-marcus' })}
        onOpen={vi.fn()}
      />,
    );
    await screen.findByText('Campaign MC-1');
    const [request] = requestsTo('GET', PATH);
    expect(request?.params.get('from')).toBe('2026-10-01');
    expect(request?.params.get('to')).toBe('2026-12-31');
    expect(request?.params.getAll('status')).toEqual(['live', 'paused']);
    expect(request?.params.getAll('type')).toEqual(['webinar']);
    expect(request?.params.getAll('owner')).toEqual(['u-marcus']);
  });

  it('sends @me as the signed-in person', async () => {
    serve([]);
    renderWithQuery(<CalendarView search={search({ owner: '@me' })} onOpen={vi.fn()} />);
    await screen.findByText('No campaigns in this date range.');
    expect(requestsTo('GET', PATH)[0]?.params.getAll('owner')).toEqual(['u-sofia']);
  });

  it('defaults to two months back and four ahead when the URL has no range', async () => {
    serve([]);
    renderWithQuery(<CalendarView search={{}} onOpen={vi.fn()} />);
    await screen.findByText('No campaigns in this date range.');
    const expected = defaultRange(todayOf());
    const params = requestsTo('GET', PATH)[0]?.params;
    expect(params?.get('from')).toBe(expected.from);
    expect(params?.get('to')).toBe(expected.to);
  });

  it('never sends the channel or text filter, and says they do not apply', async () => {
    serve([item('MC-1')]);
    renderWithQuery(
      <CalendarView search={search({ channel: 'LinkedIn', q: 'pilot' })} onOpen={vi.fn()} />,
    );
    await screen.findByText('Campaign MC-1');
    const params = requestsTo('GET', PATH)[0]?.params;
    expect(params?.has('channel')).toBe(false);
    expect(params?.has('q')).toBe(false);
    expect(screen.getByRole('note')).toHaveTextContent(
      'The channel and text filters do not apply to the calendar and are ignored.',
    );
    // Not filtered locally either: the campaign the server returned is still there.
    expect(screen.getByText('Campaign MC-1')).toBeInTheDocument();
  });

  it('shows no note without an unsupported filter', async () => {
    serve([item('MC-1')]);
    renderWithQuery(<CalendarView search={search({ status: 'live' })} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('asks again when a filter changes', async () => {
    serve([item('MC-1')]);
    const view = renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    view.rerender(<CalendarView search={search({ type: 'event' })} onOpen={vi.fn()} />);
    await waitFor(() => {
      expect(requestsTo('GET', PATH)).toHaveLength(2);
    });
    expect(requestsTo('GET', PATH)[1]?.params.getAll('type')).toEqual(['event']);
  });
});

describe('rows and bars', () => {
  it('shows a row per campaign with its key and name, never an id', async () => {
    serve([item('MC-1'), item('MC-2', { name: 'Spring webinar', type: 'webinar' })]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByRole('button', { name: 'MC-2 Spring webinar' })).toBeInTheDocument();
    const rows = within(screen.getByRole('list', { name: 'Campaigns' }));
    expect(rows.getAllByRole('listitem')).toHaveLength(2);
    expect(screen.queryByText(/u-sofia/)).toBeNull();
  });

  it('draws a bar per campaign labelled with its type, dates in its name', async () => {
    serve([
      item('MC-1'),
      item('MC-2', { name: 'Spring webinar', type: 'webinar', status: 'planned' }),
    ]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    const bar = await screen.findByRole('button', {
      name: 'Campaign MC-1, Paid ads, Oct 6 – Nov 20',
    });
    expect(bar).toHaveTextContent('Paid ads');
    expect(bar).toHaveAttribute('title', 'Campaign MC-1: Oct 6 to Nov 20');
    expect(bar).toHaveAttribute('data-plan', 'false');
    const plan = screen.getByRole('button', { name: /^Spring webinar, Webinar/ });
    expect(plan).toHaveAttribute('data-plan', 'true');
  });

  it('says an always-on campaign is open', async () => {
    serve([item('MC-1', { end: null })]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(
      await screen.findByRole('button', { name: 'Campaign MC-1, Paid ads, Oct 6 – open' }),
    ).toHaveAttribute('data-open', 'true');
  });

  it('opens the campaign from its name, its bar and its markers', async () => {
    const onOpen = vi.fn();
    serve([
      item('MC-1', {
        markers: [{ kind: 'launch', date: '2026-10-06', label: 'Launch', window: null }],
      }),
    ]);
    const user = userEvent.setup();
    renderWithQuery(<CalendarView search={search()} onOpen={onOpen} />);
    await user.click(await screen.findByRole('button', { name: 'MC-1 Campaign MC-1' }));
    await user.click(screen.getByRole('button', { name: /^Campaign MC-1, Paid ads/ }));
    await user.click(screen.getByRole('button', { name: 'Launch, Oct 6' }));
    expect(onOpen.mock.calls).toEqual([['MC-1'], ['MC-1'], ['MC-1']]);
  });

  it('keeps focus order by row: name, bar, then its markers, then the next row', async () => {
    serve([
      item('MC-1', {
        markers: [{ kind: 'launch', date: '2026-10-06', label: 'Launch', window: null }],
      }),
      item('MC-2'),
    ]);
    const user = userEvent.setup();
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByRole('button', { name: 'MC-1 Campaign MC-1' });
    const seenNames: string[] = [];
    for (let i = 0; i < 5; i += 1) {
      await user.tab();
      const active = document.activeElement;
      seenNames.push(active?.getAttribute('aria-label') ?? active?.textContent ?? '');
    }
    expect(seenNames).toEqual([
      'MC-1 Campaign MC-1',
      'Campaign MC-1, Paid ads, Oct 6 – Nov 20',
      'Launch, Oct 6',
      'MC-2 Campaign MC-2',
      'Campaign MC-2, Paid ads, Oct 6 – Nov 20',
    ]);
  });
});

describe('markers and pins', () => {
  it('shows markers and partner pins with names and titles', async () => {
    serve([
      item('MC-1', {
        markers: [
          { kind: 'launch', date: '2026-10-06', label: 'Launch', window: null },
          { kind: 'readout', date: '2026-11-05', label: '30-day readout', window: 'launch_30' },
          { kind: 'goal_due', date: '2026-11-20', label: 'Goal due', window: null },
        ],
        pins: [
          {
            kind: 'access_start',
            date: '2026-10-12',
            label: 'Acme blog: access',
            partner_key: 'p1',
          },
          {
            kind: 'published',
            date: '2026-10-22',
            label: 'Acme blog: published',
            partner_key: 'p1',
          },
        ],
      }),
    ]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    const launch = await screen.findByRole('button', { name: 'Launch, Oct 6' });
    expect(launch).toHaveAttribute('title', 'Launch: Oct 6');
    expect(launch).toHaveAttribute('data-shape', 'launch');
    expect(screen.getByRole('button', { name: '30-day readout, Nov 5' })).toHaveAttribute(
      'data-shape',
      'readout',
    );
    expect(screen.getByRole('button', { name: 'Goal due, Nov 20' })).toHaveAttribute(
      'data-shape',
      'goal',
    );
    expect(screen.getByRole('button', { name: 'Acme blog: access, Oct 12' })).toHaveAttribute(
      'data-shape',
      'access',
    );
    expect(screen.getByRole('button', { name: 'Acme blog: published, Oct 22' })).toHaveAttribute(
      'data-shape',
      'pub',
    );
  });

  it('merges pins of the same day into one button that lists them', async () => {
    serve([
      item('MC-1', {
        pins: [
          { kind: 'access_start', date: '2026-10-12', label: 'Acme: access', partner_key: 'p1' },
          { kind: 'access_start', date: '2026-10-12', label: 'Beta: access', partner_key: 'p2' },
        ],
      }),
    ]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(
      await screen.findByRole('button', { name: 'Acme: access, Beta: access, Oct 12' }),
    ).toBeInTheDocument();
  });

  it('has a legend of the types and of the markers', async () => {
    serve([item('MC-1')]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    const markers = within(screen.getByRole('list', { name: 'Marker legend' }));
    expect(markers.getAllByRole('listitem').map((li) => li.textContent)).toEqual([
      'Launch',
      'Stop',
      'Readout due',
      'Goal due',
      'Partner access granted',
      'Partner published',
    ]);
    const types = within(screen.getByRole('list', { name: 'Campaign types' }));
    expect(types.getAllByRole('listitem')).toHaveLength(9);
    expect(types.getByText('Thought leadership')).toBeInTheDocument();
  });
});

describe('time axis', () => {
  it('shows month columns of the range and a today line at the server date', async () => {
    serve([item('MC-1')]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    const months = within(screen.getByRole('list', { name: 'Months' }));
    expect(months.getAllByRole('listitem').map((m) => m.textContent)).toEqual([
      'Oct',
      'Nov',
      'Dec',
    ]);
    expect(screen.getByRole('img', { name: 'Today, Nov 2' })).toBeInTheDocument();
  });

  it('shows no today line when today is outside the range', async () => {
    serve([item('MC-1')], { today: '2027-05-01' });
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    expect(screen.queryByRole('img', { name: /^Today/ })).toBeNull();
  });
});

describe('states', () => {
  it('says it is loading', () => {
    respondWith(() => ({ body: calendar([]) }));
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(screen.getByRole('status')).toHaveTextContent('Loading the calendar…');
  });

  it('says so when no campaign is in the range', async () => {
    serve([]);
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByText('No campaigns in this date range.')).toBeInTheDocument();
  });

  it('counts the campaigns without a start date that are not shown', async () => {
    serve([item('MC-1')], { undated: 2 });
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(
      await screen.findByText('2 campaigns without a start date are not shown.'),
    ).toBeInTheDocument();
  });

  it('shows an error with a retry that reads again', async () => {
    respondWith(() => ({ status: 500, body: { title: 'Server error', status: 500 } }));
    const user = userEvent.setup();
    renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the calendar.');
    serve([item('MC-1')]);
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Campaign MC-1')).toBeInTheDocument();
  });

  it('has no serious accessibility violations', async () => {
    serve([
      item('MC-1', {
        markers: [{ kind: 'launch', date: '2026-10-06', label: 'Launch', window: null }],
      }),
    ]);
    const { container } = renderWithQuery(<CalendarView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    expect(await runAxe(container)).toEqual([]);
  });
});
