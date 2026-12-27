import { ApiError } from '@wrapt/api-client/query';
import { setModuleApi } from '@/data/module-api';
import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { useEffect, useState } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockState } from '@/mocks/state';
import type { LiveRow, LiveSourceProps, ModuleManifest } from '@/shell/sdk/manifest';
import { signInMock } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';
import { fixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { findWord, openList } from '@/test/home/words';
import { renderApp } from '@/test/render-app';

/*
 * Live now on Home (E10, E13, HL4; PRD-00 SHL-FR-146;
 * mockup `lpLive`, `lpLiveRow`; Home Focus plan D7): the shell mounts each module's headless
 * `homeLive` source with Home, orders the rows by rank and shows at most five in the list its word
 * opens; the word counts what the sources say runs. The sources here are fixtures; the modules' own rows
 * (threads, loops, A/B tests) and their live updates are tested in `src/test/home/`.
 */

const server = setupServer(...handlers);
let signed: ReturnType<typeof signInMock>;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T07:00:00Z'));
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  signed = signInMock();
  setModuleApi(signed.api);
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

function row(module: string, id: string, overrides: Partial<LiveRow> = {}): LiveRow {
  return { id, module, text: `Row ${id}`, tone: 'quiet', rank: 0, ...overrides };
}

/** A headless source that reports `rows` once mounted, and `running` when given. */
function source(rows: readonly LiveRow[], running?: number) {
  return function FixtureLive({ report }: LiveSourceProps) {
    useEffect(() => {
      report(rows, running);
    }, [report]);
    return null;
  };
}

function modulesWith(sources: Partial<Record<string, ModuleManifest['homeLive']>>) {
  return fixtureModules.map((m) => {
    const homeLive = sources[m.id];
    return homeLive ? { ...m, homeLive } : m;
  });
}

async function openHome(
  sources: Partial<Record<string, ModuleManifest['homeLive']>> = {},
  role: 'member' | 'guest' = 'member',
) {
  const services = createFixtureServices({ api: signed.api, modules: modulesWith(sources), role });
  const view = await renderApp('/', { services });
  return { ...view, user: userEvent.setup() };
}

const panel = () => openList('Live now');
/** The rows' text, one string per row. */
const rows = async () =>
  within(await panel())
    .queryAllByRole('listitem')
    .map((item) => item.textContent.replace(/\s+/g, ' ').trim());

describe('Live now (SHL-FR-146, plan E10)', () => {
  it("orders every module's rows by rank and shows at most five", async () => {
    await openHome({
      // Manifest order: tasks, meetings, threads, loops, …, ab.
      ab: source([
        row('ab', 'AB-14', {
          label: 'AB-14',
          text: 'Pricing page',
          detail: '67% of sample',
          rank: 2,
          ref: 'AB-14',
        }),
        row('ab', 'AB-13', {
          label: 'AB-13',
          text: 'Onboarding',
          detail: '82% of sample',
          rank: 2,
          ref: 'AB-13',
        }),
      ]),
      loops: source([
        row('loops', 'L-1', {
          label: 'L-1',
          text: 'Enrich new CRM companies',
          detail: 'running',
          tone: 'info',
          rank: 1,
          ref: 'L-1/run-4',
        }),
        row('loops', 'L-2', {
          label: 'L-2',
          text: 'Weekly digest',
          detail: 'running',
          tone: 'info',
          rank: 1,
          ref: 'L-2/run-9',
        }),
        row('loops', 'more', {
          text: 'and 1 more loop running',
          tone: 'info',
          muted: true,
          rank: 1,
          href: '/loops',
        }),
      ]),
      threads: source([
        row('threads', 'threads', {
          text: '2 agent threads running',
          detail: '1 failed today',
          tone: 'good',
          href: '/threads',
        }),
      ]),
    });
    await waitFor(async () => {
      expect(await rows()).toHaveLength(5);
    });
    expect(await rows()).toEqual([
      '2 agent threads running1 failed today',
      'Enrich new CRM companiesL-1 · running',
      'Weekly digestL-2 · running',
      'and 1 more loop running',
      'Pricing pageAB-14 · 67% of sample',
    ]);
  });

  it('counts on its word what the sources say runs, not the rows (D7)', async () => {
    await openHome({
      threads: source(
        [row('threads', 'threads', { text: '2 agent threads running', href: '/threads' })],
        2,
      ),
      loops: source(
        [
          row('loops', 'L-1', { label: 'L-1', text: 'Enrich', rank: 1, ref: 'L-1' }),
          row('loops', 'L-2', { label: 'L-2', text: 'Digest', rank: 1, ref: 'L-2' }),
          row('loops', 'more', { text: 'and 1 more loop running', rank: 1, href: '/loops' }),
        ],
        3,
      ),
      // A source that does not say how many runs counts its rows.
      ab: source([
        row('ab', 'AB-14', { label: 'AB-14', text: 'Pricing', tone: 'quiet', rank: 2 }),
        row('ab', 'AB-13', { label: 'AB-13', text: 'Onboarding', tone: 'quiet', rank: 2 }),
      ]),
    });
    await waitFor(async () => {
      expect(await findWord('Live now')).toHaveAccessibleName('Live now 7');
    });
    expect((await findWord('Live now')).querySelector('.lp-dot.good')).not.toBeNull();
    expect(await rows()).toHaveLength(5);
  });

  it('has no green dot on its word while nothing runs', async () => {
    await openHome({
      threads: source(
        [
          row('threads', 'threads', {
            text: '0 agent threads running',
            detail: '1 failed today',
            tone: 'bad',
            href: '/threads',
          }),
        ],
        0,
      ),
    });
    await waitFor(async () => {
      expect(await findWord('Live now')).toHaveAccessibleName('Live now 0');
    });
    expect((await findWord('Live now')).querySelector('.lp-dot')).toBeNull();
  });

  it('opens a row: a ref through its entity link, a path as a link', async () => {
    await openHome({
      threads: source([
        row('threads', 'threads', {
          text: '2 agent threads running',
          tone: 'good',
          href: '/threads',
        }),
      ]),
      loops: source([
        row('loops', 'L-1', {
          label: 'L-1',
          text: 'Enrich',
          tone: 'info',
          rank: 1,
          ref: 'L-1/run-4',
        }),
      ]),
    });
    const live = await panel();
    await waitFor(() => {
      expect(within(live).getAllByRole('listitem')).toHaveLength(2);
    });
    expect(within(live).getByRole('link', { name: /2 agent threads running/ })).toHaveAttribute(
      'href',
      '/threads',
    );
    const loop = within(live).getByRole('link', { name: /Enrich/ });
    expect(loop).toHaveAttribute('href', '/r/L-1/run-4');
    expect(loop).toHaveAttribute('data-ref', 'L-1/run-4');
  });

  it('draws each row with its module icon, and the dot of its quiet part in its tone; no dot without one', async () => {
    await openHome({
      threads: source([
        row('threads', 'threads', {
          text: 'Agents',
          detail: '1 failed today',
          tone: 'bad',
          href: '/threads',
        }),
      ]),
      loops: source([
        row('loops', 'L-1', { label: 'L-1', text: 'Loop', tone: 'info', rank: 1, ref: 'L-1' }),
        row('loops', 'more', {
          text: 'and 2 more loops running',
          tone: 'info',
          muted: true,
          rank: 1,
          href: '/loops',
        }),
      ]),
      ab: source([row('ab', 'AB-1', { text: 'Test', tone: 'quiet', rank: 2, ref: 'AB-1' })]),
    });
    const live = await panel();
    await waitFor(() => {
      expect(within(live).getAllByRole('listitem')).toHaveLength(4);
    });
    const dots = [...live.querySelectorAll('[data-live-dot]')].map((d) =>
      d.getAttribute('data-live-dot'),
    );
    // The "more" row and the test without a label or detail have no quiet part, so no dot.
    expect(dots).toEqual(['bad', 'info']);
    expect(live.querySelector('[data-live-dot="bad"]')).toHaveClass('lp-dot', 'bad');
    for (const item of within(live).getAllByRole('listitem'))
      expect(item.querySelector('.lp-it-m > svg[data-slot="icon"]')).not.toBeNull();
  });

  it('says when nothing is running', async () => {
    await openHome({ threads: source([]), loops: source([]) });
    expect(await within(await panel()).findByText('Nothing is running right now.')).toBeVisible();
  });

  it('says so too when no module has a Live now source', async () => {
    await openHome();
    expect(await within(await panel()).findByText('Nothing is running right now.')).toBeVisible();
  });

  it('waits for every source before it shows its rows', async () => {
    let release: (rows: readonly LiveRow[]) => void = () => undefined;
    function Slow({ report }: LiveSourceProps) {
      const [rows, setRows] = useState<readonly LiveRow[] | undefined>(undefined);
      release = (next) => {
        setRows(next);
      };
      useEffect(() => {
        if (rows) report(rows);
      }, [rows, report]);
      return null;
    }
    await openHome({
      threads: source([
        row('threads', 'threads', { text: 'Agents', tone: 'good', href: '/threads' }),
      ]),
      loops: Slow,
    });
    const live = await panel();
    expect(within(live).getByRole('status')).toHaveTextContent('Loading what is running');
    expect(within(live).queryAllByRole('listitem')).toHaveLength(0);
    act(() => {
      release([
        row('loops', 'L-1', { label: 'L-1', text: 'Loop', tone: 'info', rank: 1, ref: 'L-1' }),
      ]);
    });
    await waitFor(() => {
      expect(within(live).getAllByRole('listitem')).toHaveLength(2);
    });
    expect(within(live).queryByRole('status')).toBeNull();
  });

  it("keeps the other modules' rows when a source fails", async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    function Broken(): null {
      throw new Error('Fixture live failure');
    }
    await openHome({
      threads: source([
        row('threads', 'threads', { text: 'Agents', tone: 'good', href: '/threads' }),
      ]),
      loops: Broken,
    });
    await waitFor(async () => {
      expect(await rows()).toEqual(['Agents']);
    });
  });

  it('takes a source the person may not read as having nothing, not as a failure', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    function Refused(): null {
      throw new ApiError({ kind: 'forbidden', status: 403, code: 'forbidden' });
    }
    function Gone(): null {
      throw new ApiError({ kind: 'not_found', status: 404, code: 'not_found' });
    }
    await openHome({ loops: Refused, ab: Gone, threads: source([]) }, 'guest');
    expect(await within(await panel()).findByText('Nothing is running right now.')).toBeVisible();
    expect(screen.queryByText("Couldn't load what is running")).toBeNull();
    // React reports every caught error; Home does not log these as failures.
    expect(error.mock.calls.some(([first]) => String(first).startsWith('The Home source'))).toBe(
      false,
    );
  });

  it('offers Retry when no row could be read, and reads again', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let fail = true;
    function Flaky({ report }: LiveSourceProps) {
      if (fail) throw new Error('Fixture live failure');
      useEffect(() => {
        report([
          row('loops', 'L-1', { label: 'L-1', text: 'Loop', tone: 'info', rank: 1, ref: 'L-1' }),
        ]);
      }, [report]);
      return null;
    }
    const { user } = await openHome({ threads: source([]), loops: Flaky });
    const live = await panel();
    expect(await within(live).findByText("Couldn't load what is running")).toBeVisible();
    expect(within(live).queryByText('Nothing is running right now.')).toBeNull();
    // Nothing could be read: the word stands without a count, not "0" (plan D3).
    expect(await findWord('Live now')).toHaveAccessibleName('Live now');
    fail = false;
    await user.click(within(live).getByRole('button', { name: 'Retry' }));
    await waitFor(async () => {
      expect(await rows()).toEqual(['LoopL-1']);
    });
    expect(await findWord('Live now')).toHaveAccessibleName('Live now 1');
  });

  it('follows a source that reports again', async () => {
    let push: (rows: readonly LiveRow[]) => void = () => undefined;
    function Changing({ report }: LiveSourceProps) {
      useEffect(() => {
        push = report;
        report([
          row('threads', 'threads', {
            text: '2 agent threads running',
            tone: 'good',
            href: '/threads',
          }),
        ]);
      }, [report]);
      return null;
    }
    await openHome({ threads: Changing });
    await waitFor(async () => {
      expect(await rows()).toEqual(['2 agent threads running']);
    });
    act(() => {
      push([
        row('threads', 'threads', {
          text: '3 agent threads running',
          tone: 'good',
          href: '/threads',
        }),
      ]);
    });
    await waitFor(async () => {
      expect(await rows()).toEqual(['3 agent threads running']);
    });
    act(() => {
      push([]);
    });
    expect(await within(await panel()).findByText('Nothing is running right now.')).toBeVisible();
  });

  it('is the list of the word after Needs you, with no axe violations', async () => {
    await openHome({
      threads: source([
        row('threads', 'threads', { text: 'Agents', tone: 'good', href: '/threads' }),
      ]),
    });
    const needs = await findWord('Needs you');
    const word = await findWord('Live now');
    expect(needs.compareDocumentPosition(word) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const live = await panel();
    expect(live).toHaveClass('lp-fold');
    await waitFor(() => {
      expect(within(live).getAllByRole('listitem')).toHaveLength(1);
    });
    expect(await runAxe(live)).toEqual([]);
  });

  it('shows for a guest too', async () => {
    await openHome(
      {
        threads: source([
          row('threads', 'threads', { text: 'Agents', tone: 'good', href: '/threads' }),
        ]),
      },
      'guest',
    );
    await waitFor(async () => {
      expect(await rows()).toEqual(['Agents']);
    });
  });
});
