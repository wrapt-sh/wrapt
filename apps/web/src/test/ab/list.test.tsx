import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { open, setupAbWorld } from './harness';

setupAbWorld();

const list = () => screen.findByRole('navigation', { name: 'A/B test list' });
const rowKeys = async () =>
  within(await list())
    .getAllByRole('link')
    .map((a) => a.getAttribute('data-ab-key'));
const tabs = () => screen.findByRole('navigation', { name: 'A/B test tabs' });

describe('A/B list (DT10b B2, mockup vExperiments)', { timeout: 20_000 }, () => {
  it('opens on the Running tab with the first running test selected', async () => {
    const { router } = await open('/ab');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-14');
    });
    expect(await rowKeys()).toEqual(['AB-14', 'AB-13']);
    expect(within(await list()).getByRole('link', { current: 'page' })).toHaveAttribute(
      'data-ab-key',
      'AB-14',
    );
  });

  it.each(['AB-15', 'AB-12'])(
    'selects Running when it is clicked from the open %s',
    async (key) => {
      const user = userEvent.setup();
      const { router } = await open(`/ab/${key}`);
      const nav = within(await tabs());
      expect(await nav.findByRole('button', { name: /^All/ })).toHaveAttribute(
        'aria-current',
        'page',
      );
      await user.click(nav.getByRole('button', { name: /^Running/ }));
      await waitFor(() => {
        expect(nav.getByRole('button', { name: /^Running/ })).toHaveAttribute(
          'aria-current',
          'page',
        );
      });
      expect(nav.getByRole('button', { name: /^All/ })).not.toHaveAttribute('aria-current');
      expect(router.state.location.search).toMatchObject({ tab: 'running' });
    },
  );

  it('counts the tabs Running, Drafts and Past; All has no count', async () => {
    await open('/ab/AB-14');
    const bar = within(await tabs());
    await waitFor(() => {
      expect(bar.getByRole('button', { name: /^Running\s*2$/ })).toBeVisible();
    });
    expect(bar.getByRole('button', { name: /^Drafts\s*2$/ })).toBeVisible();
    expect(bar.getByRole('button', { name: /^Past\s*3$/ })).toBeVisible();
    expect(bar.getByRole('button', { name: 'All' })).toBeVisible();
  });

  it('says how many run, and that every test starts from a task', async () => {
    await open('/ab/AB-14');
    expect(await screen.findByText('2 running · every test starts from a task')).toBeVisible();
  });

  it.each([
    ['Drafts', ['AB-16', 'AB-15']],
    ['Past', ['AB-12', 'AB-11', 'AB-10']],
    ['All', ['AB-16', 'AB-15', 'AB-14', 'AB-13', 'AB-12', 'AB-11', 'AB-10']],
  ])('lists the %s tab', async (label, keys) => {
    const user = userEvent.setup();
    await open('/ab/AB-14');
    await user.click(
      await within(await tabs()).findByRole('button', { name: new RegExp(`^${label}`) }),
    );
    await waitFor(async () => {
      expect(await rowKeys()).toEqual(keys);
    });
  });

  it('draws two-line rows: key, title, status pill, lift and grade (the interval is in the title), task', async () => {
    await open('/ab/AB-14');
    const row = await within(await list()).findByRole('link', { name: /AB-14/ });
    expect(within(row).getByText('Pricing page: annual billing as the default')).toBeVisible();
    expect(within(row).getByText('Running')).toBeVisible();
    expect(within(row).getByText(/\+13\.3% · Interim/)).toBeVisible();
    expect(within(row).getByTitle(/95% interval −2% to \+31%/)).toBeVisible();
    expect(within(row).getByText(/Interim/)).toBeVisible();
    expect(within(row).getByText('T-218')).toBeVisible();
  });

  it('marks a decided test with its outcome, a draft as Draft and a rollback in words', async () => {
    await open('/ab/AB-14?tab=all');
    const rows = within(await list());
    const decided = await rows.findByRole('link', { name: /AB-12/ });
    expect(within(decided).getByText('Shipped')).toBeVisible();
    expect(within(decided).getByText(/Decision-grade/)).toBeVisible();
    expect(within(rows.getByRole('link', { name: /AB-15/ })).getByText('Draft')).toBeVisible();
    expect(
      within(rows.getByRole('link', { name: /AB-11/ })).getByText('Rolled back'),
    ).toBeVisible();
  });

  it('marks a test with an open alert', async () => {
    await open('/ab/AB-13');
    const row = await within(await list()).findByRole('link', { name: /AB-13/ });
    expect(within(row).getByText('Alert')).toBeVisible();
  });

  it('shows "No tests here." when a tab is empty', async () => {
    mockAb.fixtures = [];
    await open('/ab');
    expect(await screen.findByText('No tests here.')).toBeVisible();
  });

  it('shows the error with a retry when the list fails', async () => {
    mockAb.failing = ['/api/v1/ab'];
    await open('/ab');
    expect(await screen.findByText('The tests could not be loaded.')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
  });

  it('has the New test button, which puts the modal state in the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/ab/AB-14');
    await user.click(await screen.findByRole('button', { name: 'New test' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ new: 1 });
    });
  });

  it('moves the selection with j and k, and opens the New test state with c', async () => {
    const user = userEvent.setup();
    const { router } = await open('/ab/AB-14');
    await list();
    await user.keyboard('j');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-13');
    });
    await user.keyboard('k');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-14');
    });
    await user.keyboard('c');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ new: 1 });
    });
  });

  it('asks the server for the tab (view) one page at a time, and for the counts with a total', async () => {
    await open('/ab');
    await list();
    await waitFor(() => {
      const views = mockAb.reads.map((r) => `${r.get('view') ?? ''}:${r.get('limit') ?? ''}`);
      // The tab's page, and one read per count (a single row with the total).
      expect(views).toContain('running:50');
      expect(views).toContain('running:1');
      expect(views).toContain('drafts:1');
      expect(views).toContain('past:1');
    });
    const counts = mockAb.reads.filter((r) => r.get('limit') === '1');
    expect(counts.every((r) => r.get('include_total') === 'true')).toBe(true);
  });
});

/** More running tests than one page holds, newest change first like the server lists them. */
const crowd = (running: number) => {
  const base = mockAb.fixtures.find((f) => f.experiment.key === 'AB-14');
  if (!base) throw new Error('fixture AB-14 missing');
  const extra = Array.from({ length: running }, (_, i) => {
    const copy = structuredClone(base);
    copy.experiment.key = `AB-${String(100 + i)}`;
    copy.experiment.id = `0192f3a0-0000-7000-8000-${String(100000 + i).padStart(12, '0')}`;
    copy.experiment.title = `Crowd test ${String(i)}`;
    return copy;
  });
  mockAb.fixtures = [...mockAb.fixtures, ...extra];
};

describe('A/B list beyond the first page', { timeout: 30_000 }, () => {
  it('pages the tab with a cursor and counts from the server total, not from the loaded rows', async () => {
    const user = userEvent.setup();
    crowd(60);
    const { router } = await open('/ab?tab=running');
    // The landing replaces /ab with the first test; the frame remounts once, so wait for it.
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-14');
    });
    const nav = within(await list());
    await waitFor(async () => {
      expect((await rowKeys()).length).toBe(50);
    });
    // 2 seeded running tests plus 60 more, but only one page is loaded.
    const bar = within(await tabs());
    await waitFor(() => {
      expect(bar.getByRole('button', { name: /^Running\s*62$/ })).toBeVisible();
    });
    expect(mockAb.reads.some((r) => r.get('view') === 'running' && r.get('cursor') === null)).toBe(
      true,
    );
    await user.click(await nav.findByRole('button', { name: 'Load more' }));
    await waitFor(async () => {
      expect((await rowKeys()).length).toBe(62);
    });
    expect(nav.queryByRole('button', { name: 'Load more' })).toBeNull();
    expect(mockAb.reads.some((r) => r.get('cursor') !== null)).toBe(true);
  });

  it('keeps an older running test in Running when newer tests of other states fill the first page of All', async () => {
    crowd(0);
    const first = mockAb.fixtures[mockAb.fixtures.length - 1];
    if (!first) throw new Error('no fixtures');
    // 210 newer decided tests ahead of every running one.
    const past = mockAb.fixtures.find((f) => f.experiment.key === 'AB-12');
    if (!past) throw new Error('fixture AB-12 missing');
    const newer = Array.from({ length: 210 }, (_, i) => {
      const copy = structuredClone(past);
      copy.experiment.key = `AB-${String(200 + i)}`;
      copy.experiment.id = `0192f3a0-0000-7000-8000-${String(200000 + i).padStart(12, '0')}`;
      return copy;
    });
    mockAb.fixtures = [...newer, ...mockAb.fixtures];
    await open('/ab?tab=running');
    await waitFor(async () => {
      expect(await rowKeys()).toEqual(['AB-14', 'AB-13']);
    });
  });
});
