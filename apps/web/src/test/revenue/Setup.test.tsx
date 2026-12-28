import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import { MOCK_BAD_STRIPE_KEY, resetMockIntegrations } from '@/mocks/integrations';
import {
  mockImport,
  mockParts,
  resetMockParts,
  startMockRevenueSetup,
  type MockRevenueSetupScenario,
} from '@/mocks/plugin-setup';
import {
  mockModuleSetup,
  mockProjectsBootstrap,
  openMockModuleSetup,
  resetMockProjects,
  seedProjects,
} from '@/mocks/projects';
import { mockRevenue } from '@/mocks/revenue';
import { mockState } from '@/mocks/state';
import { mockBootstrap } from '@/shell/mocks/user';
import { reloadPage } from '@/shell/plugin-setup/reload';
import { resetPassedSetups } from '@/shell/plugin-setup/use-pending-setup';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { runAxe } from '../axe';
import { unmountAsReload } from '../setup-reload';
import { open, queryClient, server, setupRevenueWorld } from './harness';

vi.mock('@/shell/plugin-setup/reload', () => ({ reloadPage: vi.fn(() => Promise.resolve()) }));

/** Revenue's setup on first launch (PRD-15 section 5.5), over the real routes and the mock server. */
setupRevenueWorld();

const MAYA = 0;
const TOM = 1;

function reset() {
  resetMockProjects();
  resetMockIntegrations();
  resetMockParts();
  resetPassedSetups();
  resetProjects();
}
beforeEach(() => {
  reset();
  vi.mocked(reloadPage).mockClear();
});
afterEach(reset);

function boot(user = MAYA) {
  const entry = MOCK_USERS[user];
  if (entry === undefined) throw new Error('no such person');
  initProjects({ ...mockBootstrap, ...mockProjectsBootstrap(entry.user.id, entry.role) });
}

/** The page as the person gets it now: their access is what the server says at its start. */
function page(user = MAYA, url = '/revenue') {
  boot(user);
  const id = MOCK_USERS[user]?.user.id;
  return open(url, {
    user,
    dataClasses: mockState.grants
      .filter((g) => g.user_id === id && g.revoked_at === null)
      .map((g) => `dc:${g.data_class}`),
  });
}

async function first(scenario: MockRevenueSetupScenario = 'revenue', user = MAYA) {
  startMockRevenueSetup(scenario);
  const view = await page(user);
  return { ...view, user: userEvent.setup() };
}

const heading = (name: string) => screen.findByRole('heading', { level: 2, name });
const button = (name: string) => screen.getByRole('button', { name });
const card = (name: string) => screen.getByRole('radio', { name: new RegExp(`^${name}`) });
const setup = () => mockModuleSetup('default', 'revenue');
const idOf = (user: number) => MOCK_USERS[user]?.user.id ?? '';
const mayRead = (user: number) =>
  mockState.grants.some(
    (g) => g.user_id === idOf(user) && g.data_class === 'revenue' && g.revoked_at === null,
  );
const without = (...users: number[]) => {
  mockState.grants = mockState.grants.filter(
    (g) => g.data_class !== 'revenue' || !users.map(idOf).includes(g.user_id),
  );
};
const give = (id: string) => {
  const [grant] = mockState.grants;
  if (grant === undefined) throw new Error('no grant to copy');
  mockState.grants = [
    ...mockState.grants,
    { ...grant, id: `grant-${id}`, user_id: id, data_class: 'revenue', revoked_at: null },
  ];
};
/**
 * A workspace whose first page of people, also of the longest the server gives, holds nobody but
 * the administrator who still works there. `late` come after them.
 */
const manyPeople = (...late: string[]) => {
  const [maya, ...others] = mockState.users;
  if (maya === undefined) throw new Error('no such person');
  const left = Array.from({ length: 200 }, (_, i) => ({
    ...maya,
    id: `left-${String(i)}`,
    display_name: `Former Colleague ${String(i)}`,
  }));
  mockState.users = [
    maya,
    ...[...others, ...left].map((p) => ({ ...p, status: 'deactivated' as const })),
    ...late.map((name) => ({ ...maya, id: name, display_name: name, role: 'member' as const })),
  ];
};
/** What the last screen shows next to one of its lines. */
const line = (title: string) => screen.getByText(title).closest('[role="status"]') as HTMLElement;
const refresh = () => queryClient.invalidateQueries();

type User = ReturnType<typeof userEvent.setup>;

async function connect(user: User, key = 'rk_test_example') {
  await user.type(await screen.findByLabelText('Account ID'), 'acct_1Example');
  await user.type(screen.getByLabelText('Restricted key'), key);
  await user.click(button('Connect'));
}

async function toImport(user: User) {
  await heading('Who may see revenue?');
  await user.click(button('Continue'));
  await connect(user);
  expect(await screen.findByText('Stripe is connected')).toBeVisible();
  await user.click(button('Continue'));
  await heading('Importing your Stripe history');
}

describe('when Revenue asks', () => {
  it('asks the first administrator who opens it, in place of the page', async () => {
    const { container } = await first();
    expect(await heading('Who may see revenue?')).toBeVisible();
    expect(screen.queryByText('Connect Stripe', { selector: 'p' })).toBeNull();
    expect(await runAxe(container)).toEqual([]);
  });

  it('does not ask where an account is connected, and remembers that', async () => {
    openMockModuleSetup('revenue');
    await page();
    expect(await screen.findByRole('navigation', { name: 'Revenue sections' })).toBeVisible();
    await waitFor(() => {
      expect(setup()).toBe('done');
    });
  });

  it('opens the page when it cannot tell whether an account is connected', async () => {
    startMockRevenueSetup('revenue');
    server.use(http.get('/api/v1/revenue/catalog', () => problem(500, 'internal', 'No')));
    await page();
    expect(await screen.findByRole('link', { name: 'Set up Revenue' })).toBeVisible();
    expect(setup()).toBeUndefined();
  });

  it('is skipped from any question, and the empty page opens it again', async () => {
    const { user } = await first();
    await heading('Who may see revenue?');
    await user.click(button('Skip for now'));
    await user.click(await screen.findByRole('link', { name: 'Set up Revenue' }));
    expect(setup()).toBe('skipped');
    expect(await heading('Who may see revenue?')).toBeVisible();
    expect(button('Close')).toBeVisible();
  });

  it('tells a member who can set it up, with and without access to the numbers', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    const { unmount } = await first('revenue', TOM);
    expect(await screen.findByText('An administrator can set up Revenue.')).toBeVisible();
    expect(screen.queryByText('Revenue hidden')).toBeNull();
    unmount();
    mockRevenue.anyone = true;
    boot(TOM);
    await open('/revenue', { user: TOM, dataClasses: ['dc:revenue'] });
    expect(await screen.findByText('An administrator can set up Revenue.')).toBeVisible();
  });

  it('keeps a member on the page once an account is connected', async () => {
    openMockModuleSetup('revenue');
    seedProjects([{ slug: 'default', name: 'Default' }]);
    openMockModuleSetup('revenue');
    await page(TOM);
    expect(await screen.findByText('Revenue hidden')).toBeVisible();
  });
});

describe('without the analytics parts', () => {
  it('says how to add them and goes on when they are there', async () => {
    const { user, container } = await first('revenue-off');
    expect(await heading('Revenue needs one more part')).toBeVisible();
    expect(screen.getByText('wrapt server up --with-analytics')).toBeVisible();
    expect(await runAxe(container)).toEqual([]);
    await user.click(button('Check again'));
    expect(await screen.findByText(/^Not there yet\./)).toBeVisible();
    resetMockParts();
    await user.click(button('Check again'));
    expect(await heading('Who may see revenue?')).toBeVisible();
  });

  it('names the part that calculates revenue too', async () => {
    startMockRevenueSetup('revenue');
    mockParts.state = { ...mockParts.state, revenue: 'missing' };
    await page();
    expect(await heading('Revenue needs one more part')).toBeVisible();
  });

  it('says so when the parts are there and do not answer', async () => {
    await first('revenue-down');
    expect(await heading('Revenue cannot reach its analytics')).toBeVisible();
    expect(screen.getByText('wrapt server status')).toBeVisible();
    expect(screen.queryByText('wrapt server up --with-analytics')).toBeNull();
  });

  it('can be skipped', async () => {
    const { user } = await first('revenue-off');
    await heading('Revenue needs one more part');
    await user.click(button('Skip for now'));
    expect(await screen.findByRole('link', { name: 'Set up Revenue' })).toBeVisible();
    expect(setup()).toBe('skipped');
  });
});

describe('who may see revenue', () => {
  it('gives access to the administrator alone and goes on after the page loaded again', async () => {
    without(MAYA, TOM);
    const { user } = await first();
    await heading('Who may see revenue?');
    expect(card('Only me')).toBeChecked();
    await user.click(button('Continue'));
    await waitFor(() => {
      expect(reloadPage).toHaveBeenCalledOnce();
    });
    expect([mayRead(MAYA), mayRead(TOM)]).toEqual([true, false]);
    unmountAsReload(cleanup);
    await page();
    expect(await heading('Connect Stripe')).toBeVisible();
    expect(await screen.findByLabelText('Restricted key')).toBeVisible();
    expect(screen.queryByText('You need access to revenue first')).toBeNull();
  });

  it('gives access to chosen people and needs one to go on', async () => {
    without(TOM);
    const { user } = await first();
    await heading('Who may see revenue?');
    await user.click(card('Me and chosen people'));
    expect(button('Continue')).toBeDisabled();
    const people = screen.getByRole('group', { name: 'Chosen people' });
    const tom = MOCK_USERS[TOM]?.user.display_name ?? '';
    await user.click(within(people).getByRole('checkbox', { name: tom }));
    await user.click(button('Continue'));
    // The administrator had access before, so nothing about this page changes.
    expect(await heading('Connect Stripe')).toBeVisible();
    expect(reloadPage).not.toHaveBeenCalled();
    expect(mayRead(TOM)).toBe(true);
  });

  it('never takes access away and names who has it', async () => {
    const { user } = await first();
    const grants = mockState.grants;
    mockState.grants = [
      ...grants.filter((g) => !(g.user_id === idOf(TOM) && g.data_class === 'revenue')),
      {
        ...(grants[0] as (typeof grants)[number]),
        id: 'tom',
        user_id: idOf(TOM),
        data_class: 'revenue',
        revoked_at: null,
      },
    ];
    await refresh();
    expect(
      await screen.findByText(
        new RegExp(`Has access already: .*${MOCK_USERS[TOM]?.user.display_name ?? ''}`),
      ),
    ).toBeVisible();
    await user.click(button('Continue'));
    await heading('Connect Stripe');
    expect(mayRead(TOM)).toBe(true);
  });

  it('offers the people of every page, and names those who have access', async () => {
    manyPeople('Nora Vance', 'Ola Berg');
    give('Nora Vance');
    const { user } = await first();
    await heading('Who may see revenue?');
    expect(screen.getByText(/^Has access already: Nora Vance\. /)).toBeVisible();
    await user.click(card('Me and chosen people'));
    const people = screen.getByRole('group', { name: 'Chosen people' });
    expect(within(people).getAllByRole('checkbox')).toHaveLength(1);
    await user.click(within(people).getByRole('checkbox', { name: 'Ola Berg' }));
    await user.click(button('Continue'));
    await heading('Connect Stripe');
    expect(mockState.grants.filter((g) => g.user_id === 'Ola Berg')).toHaveLength(1);
  });

  it('asks while somebody on a later page has no access', async () => {
    manyPeople('Ola Berg');
    await first();
    expect(await heading('Who may see revenue?')).toBeVisible();
    expect(card('Me and chosen people')).toBeEnabled();
  });

  it('is not asked when the people of every page have access', async () => {
    manyPeople('Nora Vance');
    give('Nora Vance');
    await first();
    expect(await heading('Connect Stripe')).toBeVisible();
  });

  it('decides nothing before the last page is there', async () => {
    manyPeople('Ola Berg');
    let asked = false;
    let answer: () => void = () => undefined;
    const held = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      http.get('/api/v1/admin/users', async ({ request }) => {
        if (!new URL(request.url).searchParams.has('cursor')) return;
        asked = true;
        await held;
      }),
    );
    await first();
    await waitFor(() => {
      expect(asked).toBe(true);
    });
    await delay(50);
    expect(screen.queryByRole('heading', { level: 2 })).toBeNull();
    answer();
    expect(await heading('Who may see revenue?')).toBeVisible();
  });

  it('does not take the first page for everybody when a later one fails', async () => {
    manyPeople('Ola Berg');
    server.use(
      http.get('/api/v1/admin/users', ({ request }) =>
        new URL(request.url).searchParams.has('cursor')
          ? problem(500, 'internal', 'No')
          : undefined,
      ),
    );
    const { user } = await first();
    expect(await heading('Who may see revenue?')).toBeVisible();
    expect(screen.getByText(/^The other people cannot be read right now\./)).toBeVisible();
    expect(card('Me and chosen people')).toBeDisabled();
    await user.click(button('Continue'));
    expect(await heading('Connect Stripe')).toBeVisible();
  });

  it('stays with the reason when the server wants a fresh sign-in', async () => {
    without(MAYA);
    mockState.stepUpRequired = true;
    const { user } = await first();
    await heading('Who may see revenue?');
    await user.click(button('Continue'));
    expect(await screen.findByRole('link', { name: 'Sign in again' })).toBeVisible();
    expect(await heading('Who may see revenue?')).toBeVisible();
    expect(screen.getAllByRole('alert')).toHaveLength(1);
    expect(mayRead(MAYA)).toBe(false);
  });
});

describe('the Stripe account', () => {
  it('keeps the question open while Stripe refuses the key', async () => {
    const { user } = await first();
    await heading('Who may see revenue?');
    await user.click(button('Continue'));
    await heading('Connect Stripe');
    expect(button('Continue')).toBeDisabled();
    await connect(user, MOCK_BAD_STRIPE_KEY);
    expect(await screen.findByText(/^Stripe refused this key/)).toBeVisible();
    expect(button('Continue')).toBeDisabled();
    expect(mockRevenue.status.sources).toEqual([]);
  });
});

describe('the import', () => {
  it('shows how far it is and opens the page with the first numbers', async () => {
    const { user } = await first();
    await toImport(user);
    mockImport('reading');
    await refresh();
    expect(
      await within(line('Customers and subscriptions')).findByText('1,284 read'),
    ).toBeVisible();
    expect(
      within(line('Invoices and payments')).getByText('18,400 read, 62% of the history'),
    ).toBeVisible();
    expect(within(line('First calculation')).getByText('Starts after the import')).toBeVisible();
    expect(screen.getByRole('link', { name: 'How it is calculated' })).toHaveAttribute(
      'href',
      '/revenue/settings/methodology',
    );
    mockImport('calculating');
    await refresh();
    expect(await screen.findByText('Starts in a few minutes')).toBeVisible();
    expect(setup()).toBeUndefined();
    mockImport('ready');
    await refresh();
    expect(await screen.findByRole('navigation', { name: 'Revenue sections' })).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('opens the page also when the numbers are there before the last screen', async () => {
    const { user } = await first();
    await heading('Who may see revenue?');
    await user.click(button('Continue'));
    await connect(user);
    expect(await screen.findByText('Stripe is connected')).toBeVisible();
    mockImport('ready');
    await user.click(button('Continue'));
    expect(await screen.findByRole('navigation', { name: 'Revenue sections' })).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('can be left, and the page says how far it is', async () => {
    const { user } = await first();
    await toImport(user);
    mockImport('reading');
    await refresh();
    await user.click(button('Open Revenue'));
    expect(await screen.findByText('Importing your Stripe history')).toBeVisible();
    expect(await screen.findByText('Importing, 77%')).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('says why it stopped', async () => {
    const { user } = await first();
    await toImport(user);
    mockImport('reading');
    const [source] = mockRevenue.status.sources;
    if (source) source.status = 'invalid_credentials';
    await refresh();
    expect(await screen.findByText(/^Stripe does not accept the key any more/)).toBeVisible();
  });

  it('does not close by itself when it is opened again with the numbers there', async () => {
    openMockModuleSetup('revenue');
    const user = userEvent.setup();
    await page(MAYA, '/revenue/settings/sources');
    await user.click(await screen.findByRole('link', { name: 'Set up again' }));
    await heading('Who may see revenue?');
    await user.click(button('Continue'));
    expect(await screen.findByText('Stripe is connected')).toBeVisible();
    await user.click(button('Continue'));
    expect(await heading('Revenue is ready')).toBeVisible();
    // Neither does a later look at the same numbers close it.
    await refresh();
    expect(await heading('Revenue is ready')).toBeVisible();
    await user.click(button('Open Revenue'));
    expect(await screen.findByRole('navigation', { name: 'Revenue sections' })).toBeVisible();
  });
});
