import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { runAxe } from '../axe';
import { mockMeetings } from '@/mocks/meetings';
import { meetingId } from '@/mocks/meetings-fixtures';
import { freezeClock, open, server, setupMeetingsWorld } from './harness';

/* The Filters menu of the Calls list (CC3b S5): the URL carries them, the list API gets them. */
setupMeetingsWorld();

const calls = () => screen.findByRole('region', { name: 'Calls' });
const titles = (root: HTMLElement) =>
  within(root)
    .queryAllByRole('link')
    .map((a) => a.querySelector('[data-slot="call-title"]')?.textContent);
const filtersButton = () => screen.findByRole('button', { name: /^Filters/ });
const panel = async () => {
  await userEvent.click(await filtersButton());
  return within(await screen.findByRole('dialog', { name: 'Filters' }));
};
const lastListQuery = (seen: URL[]) => seen.at(-1)?.searchParams;
const watch = (): URL[] => {
  const seen: URL[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (url.pathname === '/api/v1/meetings') seen.push(url);
  });
  return seen;
};

describe('the Filters menu', () => {
  it('has company, participant, topic, series, dates, language and open action items', async () => {
    freezeClock();
    await open('/meetings');
    const filters = await panel();
    for (const label of ['Company', 'Topic', 'Series', 'From', 'To', 'Language']) {
      expect(filters.getByLabelText(label)).toBeVisible();
    }
    expect(filters.getByRole('checkbox', { name: 'Only my calls' })).toBeVisible();
    expect(filters.getByRole('checkbox', { name: 'With open action items' })).toBeVisible();
  });

  it('keeps the chips next to it, and shows how many filters are on', async () => {
    freezeClock();
    await open('/meetings?series=' + meetingId(900) + '&from=2026-10-01');
    const group = await screen.findByRole('group', { name: 'Filter calls' });
    for (const name of ['All', 'Customer', 'Internal', 'Zoom', 'Google Meet']) {
      expect(within(group).getByRole('button', { name })).toBeVisible();
    }
    expect(await filtersButton()).toHaveTextContent('Filters 2');
  });
});

describe('series_filter_is_fed_by_the_series_list', () => {
  it('lists the series by title; choosing one puts it in the URL and limits the list', async () => {
    freezeClock();
    const seen = watch();
    const { router } = await open('/meetings');
    const filters = await panel();
    const select = filters.getByLabelText('Series');
    await within(select).findByRole('option', { name: 'Weekly planning' });
    await userEvent.selectOptions(select, 'Weekly planning');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ series: meetingId(900) });
    });
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('series')).toBe(meetingId(900));
    });
    await waitFor(async () => {
      expect(titles(await calls())).toEqual(['Weekly planning']);
    });
  });
});

describe('list filters map to the API', () => {
  it('open action items sends has_open_action_items=true', async () => {
    freezeClock();
    const seen = watch();
    const { router } = await open('/meetings');
    const filters = await panel();
    await userEvent.click(filters.getByRole('checkbox', { name: 'With open action items' }));
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('has_open_action_items')).toBe('true');
    });
    expect(router.state.location.search).toMatchObject({ open: true });
  });

  it('dates send from and to, and the list holds the days in between', async () => {
    freezeClock();
    const seen = watch();
    await open('/meetings');
    const filters = await panel();
    await userEvent.type(filters.getByLabelText('From'), '2026-10-27');
    await userEvent.type(filters.getByLabelText('To'), '2026-10-27');
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('from')).toBe('2026-10-27');
      expect(lastListQuery(seen)?.get('to')).toBe('2026-10-27');
    });
    await waitFor(async () => {
      const shown = titles(await calls());
      expect(shown.length).toBeGreaterThan(0);
      expect(shown).not.toContain('Larkspur Bank: renewal');
    });
  });

  it('language and topic are sent as given', async () => {
    freezeClock();
    const seen = watch();
    await open('/meetings');
    const filters = await panel();
    await userEvent.selectOptions(filters.getByLabelText('Language'), 'English');
    await userEvent.type(filters.getByLabelText('Topic'), 'planning');
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('language')).toBe('en');
      expect(lastListQuery(seen)?.get('topic')).toBe('planning');
    });
  });

  it('"Only my calls" sends participant=me', async () => {
    freezeClock();
    const seen = watch();
    await open('/meetings');
    const filters = await panel();
    await userEvent.click(filters.getByRole('checkbox', { name: 'Only my calls' }));
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('participant')).toBe('me');
    });
  });

  it('company is picked by name; the request carries its key, the screen its name', async () => {
    freezeClock();
    const seen = watch();
    const { router } = await open('/meetings');
    const filters = await panel();
    // One paste is one search. Typing it key by key sends nine searches, each aborted by the next
    // key, and on a busy runner their cancelled handlers crowd out the last answer (CI, 2026-12-01).
    await userEvent.click(filters.getByLabelText('Company'));
    await userEvent.paste('Northwind');
    await userEvent.click(await filters.findByRole('option', { name: /Northwind/ }));
    await waitFor(() => {
      expect(lastListQuery(seen)?.get('company')).toBe('C-8');
    });
    expect(router.state.location.search).toMatchObject({ company: 'C-8' });
    expect(
      await screen.findByRole('button', { name: /Remove filter Company: Northwind/ }),
    ).toBeVisible();
  }, 15_000);

  it('a filter from the URL shows as a removable chip; removing it clears the URL', async () => {
    freezeClock();
    const { router } = await open('/meetings?series=' + meetingId(900));
    const chip = await screen.findByRole('button', {
      name: 'Remove filter Series: Weekly planning',
    });
    await userEvent.click(chip);
    await waitFor(() => {
      expect((router.state.location.search as { series?: string }).series).toBeUndefined();
    });
  });

  it('Clear all removes every filter', async () => {
    freezeClock();
    const { router } = await open('/meetings?from=2026-10-01&open=true');
    const filters = await panel();
    await userEvent.click(filters.getByRole('button', { name: 'Clear all' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });

  it('points an empty list to Admin > Integrations when no source is connected', async () => {
    freezeClock();
    const before = mockMeetings.recorder;
    mockMeetings.recorder = { ...before, connections: [] };
    try {
      server.use(
        http.get('/api/v1/meetings', () => HttpResponse.json({ items: [], next_cursor: null })),
      );
      await open('/meetings');
      const list = within(await calls());
      expect(await list.findByText('No calls yet.')).toBeVisible();
      expect(await list.findByRole('link', { name: 'Admin > Integrations' })).toHaveAttribute(
        'href',
        '/admin/integrations',
      );
    } finally {
      mockMeetings.recorder = before;
    }
  });

  it('says so when no call passes the filters', async () => {
    freezeClock();
    server.use(
      http.get('/api/v1/meetings', () => HttpResponse.json({ items: [], next_cursor: null })),
    );
    await open('/meetings?topic=nothing');
    expect(await within(await calls()).findByText('No calls match these filters.')).toBeVisible();
  });

  it('has no serious accessibility violations with the panel open', async () => {
    freezeClock();
    const { baseElement } = await open('/meetings?series=' + meetingId(900));
    await panel();
    expect(await runAxe(baseElement)).toEqual([]);
  });
});
