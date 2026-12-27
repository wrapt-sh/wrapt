import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import type { Segment } from '@/mocks/meetings-types';
import { runAxe } from '../axe';
import { open, server, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

afterEach(() => {
  vi.restoreAllMocks();
});

const panel = () => screen.findByRole('tabpanel', { name: /^Transcript/ });
const lines = async () => within(await panel()).findAllByRole('listitem');
const primary = (key: string) => {
  const capture = mockMeetings.records.get(key)?.captures.find((c) => c.view.primary);
  if (!capture) throw new Error('fixture');
  return capture;
};
const speakerOf = (key: string, label: string): string =>
  primary(key).transcript.speakers.find((x) => x.label === label)?.id ?? '';
const tabCount = async (name: RegExp) =>
  (await screen.findByRole('tab', { name })).querySelector('span')?.textContent;

describe('the Transcript tab (CC2b G9.7, D23)', () => {
  it('lists the lines as the mockup: time, speaker, words, with "From Granola · N lines" above', async () => {
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    const total = primary('M-41').transcript.segments.length;
    expect(await view.findByText(`From Granola · ${String(total)} lines`)).toBeVisible();
    const rows = await lines();
    expect(rows).toHaveLength(total);
    const first = within(rows[0] as HTMLElement);
    expect(first.getByRole('button', { name: '00:12' })).toHaveAttribute(
      'title',
      'Highlight this line',
    );
    expect(first.getByText('Maya Lind')).toBeVisible();
    expect(first.getByText(/Morning. Three things today/)).toBeVisible();
    // Half an hour in, the offset keeps minutes; an hour in it gets hours.
    expect(view.getByRole('button', { name: '38:05' })).toBeVisible();
    expect(view.getByRole('searchbox', { name: 'Find in transcript' })).toBeVisible();
  });

  it('formats an offset past an hour as h:mm:ss', async () => {
    const segments = primary('M-41').transcript.segments;
    const last = segments[segments.length - 1];
    if (!last) throw new Error('fixture');
    last.start_ms = 3_725_000;
    await open('/meetings/M-41?tab=transcript');
    expect(await within(await panel()).findByRole('button', { name: '1:02:05' })).toBeVisible();
  });

  it('finds lines: the accent pill counts them, matches are marked, and the tab count agrees', async () => {
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    await lines();
    await userEvent.type(view.getByRole('searchbox', { name: 'Find in transcript' }), 'pricing');
    const wanted = primary('M-41').transcript.segments.filter((s) =>
      s.text.toLowerCase().includes('pricing'),
    ).length;
    expect(wanted).toBeGreaterThan(1);
    expect(await view.findByText(`${String(wanted)} matches`)).toBeVisible();
    expect(view.queryByText(/From Granola/)).toBeNull();
    const rows = await lines();
    expect(rows.filter((r) => r.hasAttribute('data-match'))).toHaveLength(wanted);
    expect(rows[0]?.querySelector('mark')?.textContent.toLowerCase()).toBe('pricing');
    await waitFor(async () => {
      expect(await tabCount(/^Transcript/)).toBe(String(wanted));
    });
  });

  it('says "1 match" in the singular', async () => {
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    await lines();
    await userEvent.type(view.getByRole('searchbox', { name: 'Find in transcript' }), 'Northwind');
    expect(await view.findByText(/^\d+ match(es)?$/)).toBeVisible();
    await userEvent.clear(view.getByRole('searchbox', { name: 'Find in transcript' }));
    await userEvent.type(
      view.getByRole('searchbox', { name: 'Find in transcript' }),
      'quote or a short case',
    );
    expect(await view.findByText('1 match')).toBeVisible();
  });

  it('uses the Calls search while the find box is empty, and the find box wins when typed', async () => {
    await open('/meetings/M-41?tab=transcript&q=webinar');
    const view = within(await panel());
    const wanted = primary('M-41').transcript.segments.filter((s) =>
      s.text.toLowerCase().includes('webinar'),
    ).length;
    expect(await view.findByText(`${String(wanted)} matches`)).toBeVisible();
    await userEvent.type(view.getByRole('searchbox', { name: 'Find in transcript' }), 'recap');
    expect(await view.findByText('1 match')).toBeVisible();
  });

  it('marks the current line from ?t= and centres it, on load and on change', async () => {
    const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
    await open('/meetings/M-41?t=70');
    const rows = await lines();
    // 70 s: the last line that starts at or before it is the one at 01:05.
    const now = rows.filter((r) => r.hasAttribute('data-now'));
    expect(now).toHaveLength(1);
    expect(now[0]).toHaveTextContent('01:05');
    expect(now[0]).toHaveAttribute('aria-current', 'true');
    await waitFor(() => {
      expect(scroll).toHaveBeenCalledWith({ block: 'center' });
    });
    expect(scroll.mock.contexts.at(-1)).toBe(now[0]);
    // Highlighting another line sets ?t= and moves the mark.
    await userEvent.click(within(rows[4] as HTMLElement).getAllByRole('button')[0] as HTMLElement);
    await waitFor(() => {
      expect(rows[4]).toHaveAttribute('data-now');
    });
    expect(rows[2]).not.toHaveAttribute('data-now');
    expect(scroll.mock.contexts.at(-1)).toBe(rows[4]);
  });

  it('puts the highlighted line in the URL, keeping the tab', async () => {
    const { router } = await open('/meetings/M-41?tab=transcript');
    const rows = await lines();
    await userEvent.click(within(rows[1] as HTMLElement).getAllByRole('button')[0] as HTMLElement);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'transcript', t: 31 });
    });
  });

  it('marks nothing before the first line', async () => {
    await open('/meetings/M-41?tab=transcript&t=3');
    const rows = await lines();
    expect(rows.some((r) => r.hasAttribute('data-now'))).toBe(false);
  });

  it('filters by speaker with the API param, and offers every speaker by name', async () => {
    const requested: string[] = [];
    server.events.on('request:start', ({ request }) => {
      if (request.url.includes('/transcript')) requested.push(request.url);
    });
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    const all = (await lines()).length;
    const select = view.getByRole('combobox', { name: 'Speaker' });
    expect(
      within(select)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual(['All speakers', 'Maya Lind', 'Sofia Reyes', 'Tom Becker', 'Priya Nair']);
    await userEvent.selectOptions(select, 'Tom Becker');
    await waitFor(async () => {
      const rows = await lines();
      expect(rows.length).toBeLessThan(all);
      expect(rows.every((r) => r.textContent.includes('Tom Becker'))).toBe(true);
    });
    expect(requested.some((u) => /speaker=/.test(u))).toBe(true);
    await userEvent.selectOptions(select, 'All speakers');
    await waitFor(async () => {
      expect(await lines()).toHaveLength(all);
    });
  });

  it('offers the other capture only when there is one, by the note-taker and the time', async () => {
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    const select = await view.findByRole('combobox', { name: 'Transcript from' });
    const options = within(select)
      .getAllByRole('option')
      .map((o) => o.textContent);
    expect(options).toHaveLength(2);
    expect(options[0]).toMatch(/^Maya Lind · /);
    expect(options[1]).toMatch(/^Tom Becker · /);
    expect(options.join(' ')).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}/);
  });

  it('has no capture select for a meeting with one note', async () => {
    await open('/meetings/M-46?tab=transcript');
    const view = within(await panel());
    await lines();
    expect(view.queryByRole('combobox', { name: 'Transcript from' })).toBeNull();
  });

  it('reads the other capture, which is in the URL, with its own lines', async () => {
    const { router } = await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    const other = mockMeetings.records.get('M-41')?.captures.find((c) => !c.view.primary);
    if (!other) throw new Error('fixture');
    const select = await view.findByRole('combobox', { name: 'Transcript from' });
    const option = within(select)
      .getAllByRole('option')
      .find((o) => o.textContent.startsWith('Tom Becker'));
    await userEvent.selectOptions(select, option as HTMLElement);
    await waitFor(async () => {
      expect(await lines()).toHaveLength(other.transcript.segments.length);
    });
    expect(router.state.location.search).toMatchObject({
      tab: 'transcript',
      capture: other.view.id,
    });
    expect(view.getByText(/plus thirteen percent/)).toBeVisible();
    // The primary one is the plain URL again.
    await userEvent.selectOptions(select, within(select).getAllByRole('option')[0] as HTMLElement);
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('capture');
    });
  });

  it('lets the meeting owner rename an anonymous label, and shows the name on every line', async () => {
    await open('/meetings/M-46?tab=transcript');
    const view = within(await panel());
    await lines();
    const labelled = view.getAllByRole('button', { name: /Rename Speaker 2/ });
    expect(labelled.length).toBeGreaterThan(0);
    await userEvent.click(labelled[0] as HTMLElement);
    const box = view.getByRole('textbox', { name: 'Name of Speaker 2' });
    await userEvent.clear(box);
    await userEvent.type(box, 'Ivo Marek{Enter}');
    await waitFor(() => {
      expect(writesTo(`/speakers/${speakerOf('M-46', 'Speaker 2')}`)).toHaveLength(1);
    });
    const write = writesTo(`/speakers/${speakerOf('M-46', 'Speaker 2')}`)[0];
    expect(write?.body).toEqual({ display_name: 'Ivo Marek' });
    expect(write?.ifMatch).toMatch(/^"\d+"$/);
    await waitFor(() => {
      expect(view.queryByText('Speaker 2')).toBeNull();
    });
    expect((await lines()).filter((r) => r.textContent.includes('Ivo Marek'))).toHaveLength(
      labelled.length,
    );
  });

  it('Escape leaves the label alone and sends nothing', async () => {
    await open('/meetings/M-46?tab=transcript');
    const view = within(await panel());
    await lines();
    await userEvent.click(
      view.getAllByRole('button', { name: /Rename Speaker 2/ })[0] as HTMLElement,
    );
    await userEvent.type(
      view.getByRole('textbox', { name: 'Name of Speaker 2' }),
      'Nobody{Escape}',
    );
    expect(view.queryByRole('textbox')).toBeNull();
    expect(writesTo('/speakers/')).toHaveLength(0);
    expect(view.getAllByText('Speaker 2').length).toBeGreaterThan(0);
  });

  it('offers no rename to someone who is not the owner, nor for a named speaker', async () => {
    await open('/meetings/M-46?tab=transcript', { user: 1 });
    const view = within(await panel());
    await lines();
    expect(view.getAllByText('Speaker 2').length).toBeGreaterThan(0);
    expect(view.queryByRole('button', { name: /Rename/ })).toBeNull();
  });

  it('never offers a rename on a named speaker', async () => {
    await open('/meetings/M-46?tab=transcript');
    const view = within(await panel());
    await lines();
    expect(view.queryByRole('button', { name: /Rename Maya/ })).toBeNull();
  });

  it(
    'loads every page of a long transcript, after showing the first',
    { timeout: 30_000 },
    async () => {
      const record = primary('M-41');
      const seed = record.transcript.segments[0] as Segment;
      const extra: Segment[] = Array.from({ length: 1300 }, (_, i) => ({
        ...seed,
        seq: 1000 + i,
        start_ms: 4_000_000 + i * 1000,
        end_ms: 4_000_900 + i * 1000,
        text: `Filler line number ${String(i)}.`,
      }));
      record.transcript.segments.push(...extra);
      const total = record.transcript.segments.length;
      const starts: string[] = [];
      server.events.on('request:start', ({ request }) => {
        const u = new URL(request.url);
        if (u.pathname.endsWith('/transcript')) starts.push(u.searchParams.get('from_ms') ?? '');
      });
      await open('/meetings/M-41?tab=transcript');
      const view = within(await panel());
      await view.findAllByRole('listitem');
      // Every page was loaded: the count is the loaded data (1,300 lines are above the 200-row
      // window, so a window of them is mounted, and every line is counted for assistive tech).
      expect(
        await view.findByText(`From Granola \u00b7 ${String(total)} lines`, undefined, {
          timeout: 20_000,
        }),
      ).toBeVisible();
      const items = within(view.getByRole('list', { name: 'Transcript' })).getAllByRole('listitem');
      expect(items.length).toBeLessThan(total);
      expect(items[0]).toHaveAttribute('aria-setsize', String(total));
      expect(starts.filter((s) => s !== '').length).toBeGreaterThanOrEqual(2);
    },
  );

  it('"Try again" recovers a failed later window even when the first one is unchanged', async () => {
    mockMeetings.transcriptWindow = 4;
    const total = primary('M-41').transcript.segments.length;
    let failures = 1;
    server.use(
      http.get('/api/v1/meetings/:key/transcript', ({ request }) => {
        if (new URL(request.url).searchParams.get('from_ms') === null || failures === 0)
          return undefined;
        failures -= 1;
        return HttpResponse.json(
          { type: 'about:blank', title: 'Unavailable', status: 503 },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }),
    );
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    const retry = await view.findByRole('button', { name: 'Try again' });
    expect(await lines()).toHaveLength(4);
    await userEvent.click(retry);
    await waitFor(
      async () => {
        expect(await lines()).toHaveLength(total);
      },
      { timeout: 2000 },
    );
    expect(view.queryByRole('button', { name: 'Try again' })).toBeNull();
  });

  it('says when there is no transcript, and while it loads', async () => {
    primary('M-41').transcript.segments.length = 0;
    await open('/meetings/M-41?tab=transcript');
    const view = within(await panel());
    expect(view.getByRole('status')).toHaveTextContent('Loading');
    expect(await view.findByText('No transcript.')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/meetings/M-41?tab=transcript&t=70');
    await lines();
    expect(await runAxe(container)).toEqual([]);
  });
});
