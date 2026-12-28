import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockCrm, resetMockCrm } from '@/mocks/crm';
import { mockPricing } from '@/mocks/crm-pricing';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import {
  addMockStripeConnection,
  currentMockConnections,
  MOCK_BAD_STRIPE_KEY,
  resetMockIntegrations,
} from '@/mocks/integrations';
import { startMockCrmSetup, type MockSetupScenario } from '@/mocks/plugin-setup';
import {
  mockModuleSetup,
  mockProjectsBootstrap,
  openMockModuleSetup,
  resetMockProjects,
  seedProjects,
  setIsolation,
} from '@/mocks/projects';
import { mockRevenue, resetMockRevenue } from '@/mocks/revenue';
import { mockState } from '@/mocks/state';
import { mockBootstrap } from '@/shell/mocks/user';
import { reloadPage } from '@/shell/plugin-setup/reload';
import { resetPassedSetups } from '@/shell/plugin-setup/use-pending-setup';
import { initProjects } from '@/shell/projects/store';
import { runAxe } from '../axe';
import { unmountAsReload } from '../setup-reload';
import { open, queryClient, server, setupCrmWorld, writesTo } from './harness';

vi.mock('@/shell/plugin-setup/reload', () => ({ reloadPage: vi.fn(() => Promise.resolve()) }));

/** The CRM's setup on first launch (PRD-15 section 5.5), over the real routes and the mock server. */
setupCrmWorld();

const MAYA = 0;
const TOM = 1;

beforeEach(() => {
  resetMockProjects();
  resetMockRevenue();
  resetMockIntegrations();
  resetPassedSetups();
});
afterEach(() => {
  resetMockProjects();
  resetMockIntegrations();
  resetPassedSetups();
});

/** What the page learns when it starts. */
function boot(user = MAYA) {
  const entry = MOCK_USERS[user];
  if (entry === undefined) throw new Error('no such person');
  initProjects({ ...mockBootstrap, ...mockProjectsBootstrap(entry.user.id, entry.role) });
}

async function first(scenario: MockSetupScenario, url = '/crm', user = MAYA) {
  startMockCrmSetup(scenario);
  boot(user);
  const view = await open(url, { user });
  return { ...view, user: userEvent.setup() };
}

const heading = (name: string) => screen.findByRole('heading', { level: 2, name });
const button = (name: string) => screen.getByRole('button', { name });
const card = (name: string) => screen.getByRole('radio', { name: new RegExp(`^${name}`) });
/** The CRM itself: its tabs are there. */
const crmIsOpen = () => screen.findByRole('link', { name: /^Companies/ });
const setup = () => mockModuleSetup('default', 'crm');
const saved = () => writesTo('/crm/pipelines/sales').map((w) => w.body as { pricing: unknown });

/** The writes the server gets from now on, as `METHOD path`. */
function watch(): string[] {
  const seen: string[] = [];
  const onStart = ({ request }: { request: Request }) => {
    if (request.method !== 'GET')
      seen.push(`${request.method} ${new URL(request.url).pathname.replace('/api/v1/', '')}`);
  };
  server.events.on('request:start', onStart);
  return seen;
}

async function toStripe(user: ReturnType<typeof userEvent.setup>) {
  await heading('Where do deal values come from?');
  await user.click(button('Continue'));
}

async function fillKey(
  user: ReturnType<typeof userEvent.setup>,
  { account = 'acct_1Example', key = 'rk_test_example' } = {},
) {
  await user.type(await screen.findByLabelText('Account ID'), account);
  await user.type(screen.getByLabelText('Restricted key'), key);
  await user.click(button('Connect'));
}

describe('when the CRM asks', () => {
  it('asks the first administrator who opens it, in place of the pipeline', async () => {
    const { container } = await first('crm');
    expect(await heading('Where do deal values come from?')).toBeVisible();
    // The title stays, there is nothing to go to yet.
    expect(screen.getByRole('heading', { level: 1, name: 'CRM' })).toBeVisible();
    expect(screen.queryByRole('link', { name: /^Companies/ })).toBeNull();
    expect(setup()).toBeUndefined();
    expect(await runAxe(container)).toEqual([]);
  });

  it('never asks a member, who can use the CRM at once', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    await first('crm', '/crm', TOM);
    expect(await crmIsOpen()).toBeVisible();
    expect(screen.queryByText('Where do deal values come from?')).toBeNull();
  });

  it('tells a member who can set an empty CRM up, until somebody did', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    const { unmount } = await first('crm', '/crm', TOM);
    expect(await screen.findByText('An administrator can set up the CRM.')).toBeVisible();
    unmount();
    resetMockProjects();
    boot(TOM);
    await open('/crm', { user: TOM });
    expect((await screen.findAllByText('No companies')).length).toBeGreaterThan(0);
    expect(screen.queryByText('An administrator can set up the CRM.')).toBeNull();
  });

  it('does not ask in a CRM that is in use, and remembers that', async () => {
    resetMockCrm();
    openMockModuleSetup('crm');
    boot();
    await open('/crm');
    expect(await crmIsOpen()).toBeVisible();
    await waitFor(() => {
      expect(setup()).toBe('done');
    });
  });

  it('opens the CRM when it cannot tell whether it is in use', async () => {
    startMockCrmSetup('crm');
    server.use(http.get('/api/v1/companies', () => problem(500, 'internal', 'No')));
    boot();
    await open('/crm');
    expect(await crmIsOpen()).toBeVisible();
    expect(setup()).toBeUndefined();
  });

  it('is skipped once and does not come back', async () => {
    const { user, router } = await first('crm');
    await heading('Where do deal values come from?');
    await user.click(button('Skip for now'));
    expect(await crmIsOpen()).toBeVisible();
    expect(setup()).toBe('skipped');
    await router.navigate({ to: '/crm/companies' });
    expect(await crmIsOpen()).toBeVisible();
    expect(screen.queryByText('Where do deal values come from?')).toBeNull();
  });

  it('is skipped also when that cannot be saved', async () => {
    const { user } = await first('crm');
    server.use(
      http.post('/api/v1/projects/:slug/modules/:module\\:finishSetup', () =>
        problem(500, 'internal', 'No'),
      ),
    );
    await heading('Where do deal values come from?');
    await user.click(button('Skip for now'));
    expect(await crmIsOpen()).toBeVisible();
  });
});

describe('the end', () => {
  it.each([
    ['Open the CRM', undefined],
    ['Add a company', /New company/],
  ])('opens the CRM with "%s" also when that cannot be saved', async (name, dialog) => {
    const { user, router } = await first('crm-off');
    server.use(
      http.post('/api/v1/projects/:slug/modules/:module\\:finishSetup', () =>
        problem(500, 'internal', 'No'),
      ),
    );
    await heading('Where do deal values come from?');
    await user.click(button('Continue'));
    await user.click(await screen.findByRole('button', { name }));
    // The dialog hides the page behind it from a screen reader.
    if (dialog === undefined) expect(await crmIsOpen()).toBeVisible();
    else expect(await screen.findByRole('dialog', { name: dialog })).toBeVisible();
    expect(router.state.location.pathname).toBe('/crm');
    // Nothing was recorded, so it is offered again another time, and the person knows.
    expect(setup()).toBeUndefined();
    expect(
      await screen.findByText('Not saved, so the questions come back next time'),
    ).toBeInTheDocument();
  });
});

describe('typed values', () => {
  it('end the setup without a change to the pipeline', async () => {
    const { user } = await first('crm');
    await heading('Where do deal values come from?');
    await user.click(card('Typed on each deal'));
    await user.click(button('Continue'));
    expect(await heading('The CRM is ready')).toBeVisible();
    expect(screen.getByText('You type the value on each deal.')).toBeVisible();
    await user.click(button('Open the CRM'));
    expect(await crmIsOpen()).toBeVisible();
    expect(setup()).toBe('done');
    expect(saved()).toEqual([]);
  });

  it('are the only choice without analytics, and it says why', async () => {
    const { user } = await first('crm-off');
    await heading('Where do deal values come from?');
    expect(card('Stripe prices')).toBeDisabled();
    expect(card('Typed on each deal')).toBeChecked();
    expect(
      screen.getByText('Stripe prices need analytics, which is off on this server.'),
    ).toBeVisible();
    await user.click(button('Continue'));
    expect(await heading('The CRM is ready')).toBeVisible();
  });

  it('lead to the first company from the last screen', async () => {
    const { user, router } = await first('crm-off');
    await heading('Where do deal values come from?');
    await user.click(button('Continue'));
    await user.click(await screen.findByRole('button', { name: 'Add a company' }));
    expect(await screen.findByRole('dialog', { name: /New company/ })).toBeVisible();
    expect(router.state.location.pathname).toBe('/crm');
    expect(setup()).toBe('done');
  });
});

describe('Stripe prices', () => {
  it('connect the account, offer its products and set the pipeline', async () => {
    const { user } = await first('crm');
    const writes = watch();
    await toStripe(user);
    expect(await heading('Connect Stripe')).toBeVisible();
    expect(button('Continue')).toBeDisabled();
    await fillKey(user);
    expect(await heading('What do you sell?')).toBeVisible();
    expect(writes).toEqual([
      'POST integrations/connections:connect',
      'POST projects/default/resources',
      'POST revenue/sources',
    ]);

    const products = within(
      await screen.findByRole('group', { name: 'Products a deal can use' }),
    ).getAllByRole('checkbox');
    expect(products.length).toBeGreaterThan(1);
    for (const product of products) expect(product).toBeChecked();
    const [leftOut] = products;
    if (leftOut === undefined) throw new Error('no products');
    await user.click(leftOut);
    await user.selectOptions(
      screen.getByLabelText('What does a quantity count?'),
      'Seats (company field)',
    );
    await user.click(button('Continue'));

    expect(await heading('The CRM is ready')).toBeVisible();
    expect(screen.getByText('Deals use your Stripe prices.')).toBeVisible();
    expect(saved()).toHaveLength(1);
    const pricing = saved()[0]?.pricing as { offer: unknown[] };
    expect(pricing).toMatchObject({
      mode: 'stripe',
      counted_field: { entity: 'company', key: 'seats' },
    });
    // Whole products, so that later prices are offered too.
    expect(pricing.offer).toHaveLength(products.length - 1);
    for (const entry of pricing.offer) expect(Object.keys(entry as object)).toEqual(['product_id']);
  });

  it('need a product to go on', async () => {
    const { user } = await first('crm-stripe');
    await toStripe(user);
    const group = await screen.findByRole('group', { name: 'Products a deal can use' });
    for (const product of within(group).getAllByRole('checkbox')) await user.click(product);
    expect(button('Continue')).toBeDisabled();
  });

  it('can be chosen later while the products are still being read', async () => {
    const { user } = await first('crm-reading');
    await toStripe(user);
    expect(await screen.findByText('Reading your products')).toBeVisible();
    expect(button('Continue')).toBeDisabled();
    await user.click(button('Choose later'));
    expect(
      await screen.findByText('You type the value on each deal until you choose products.'),
    ).toBeVisible();
    expect(saved()).toEqual([]);
  });

  it('can wait: Connect later keeps typed values', async () => {
    const { user } = await first('crm');
    await toStripe(user);
    await heading('Connect Stripe');
    await user.click(button('Connect later'));
    expect(
      await screen.findByText('You type the value on each deal until Stripe is connected.'),
    ).toBeVisible();
  });

  it('say when somebody else changed the pipeline meanwhile', async () => {
    const { user } = await first('crm-stripe');
    await toStripe(user);
    await screen.findByRole('group', { name: 'Products a deal can use' });
    mockCrm.pipelineVersion += 1;
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(await heading('What do you sell?')).toBeVisible();
  });

  it('never write over what somebody else saved, also after the page read it', async () => {
    const { user } = await first('crm-stripe');
    await toStripe(user);
    const group = await screen.findByRole('group', { name: 'Products a deal can use' });
    const [mine, ...others] = within(group).getAllByRole('checkbox');
    if (mine === undefined) throw new Error('no products');
    await user.click(mine);
    // Another administrator chooses one product, and the page hears of it.
    const theirs = {
      ...mockPricing.rule,
      mode: 'stripe' as const,
      offer: [{ product_id: 'prod_seats' }],
    };
    mockPricing.rule = theirs;
    mockCrm.pipelineVersion += 1;
    await queryClient.invalidateQueries();
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Somebody else changed this in the meantime. These are their choices now.',
    );
    expect(mockPricing.rule).toEqual(theirs);
    expect(others.length).toBeGreaterThan(0);
    expect(within(group).getAllByRole('checkbox', { checked: true })).toHaveLength(1);
    // Their choices can be kept or changed from here.
    await user.click(button('Continue'));
    expect(await heading('The CRM is ready')).toBeVisible();
    expect(mockPricing.rule).toMatchObject({
      mode: 'stripe',
      offer: [{ product_id: 'prod_seats' }],
    });
  });
});

describe('connecting Stripe', () => {
  it('checks both fields before it sends anything', async () => {
    const { user } = await first('crm');
    const writes = watch();
    await toStripe(user);
    await fillKey(user, { account: 'example', key: 'pk_live_example' });
    expect(screen.getByText('An account ID starts with acct_.')).toBeVisible();
    expect(
      screen.getByText('This is a publishable key. Create a secret key instead.'),
    ).toBeVisible();
    expect(writes).toEqual([]);
  });

  it('connects with Enter and says when Stripe refuses the key', async () => {
    const { user } = await first('crm');
    await toStripe(user);
    await user.type(await screen.findByLabelText('Account ID'), 'acct_1Example');
    await user.type(screen.getByLabelText('Restricted key'), `${MOCK_BAD_STRIPE_KEY}{Enter}`);
    expect(await screen.findByText(/Stripe refused this key/)).toBeVisible();
    expect(await heading('Connect Stripe')).toBeVisible();
  });

  it.each([
    ['the binding', '/api/v1/projects/:slug/resources'],
    ['the source', '/api/v1/revenue/sources'],
  ])('goes on after a run that broke off at %s, without the key', async (_, path) => {
    const { user } = await first('crm');
    server.use(http.post(path, () => problem(500, 'internal', 'No'), { once: true }));
    await toStripe(user);
    await fillKey(user);
    expect(await screen.findByText('Stripe · Default')).toBeVisible();
    expect(screen.queryByLabelText('Restricted key')).toBeNull();
    await user.click(button('Use it here: Stripe · Default'));
    expect(await heading('What do you sell?')).toBeVisible();
  });

  it('names the project that uses the account already', async () => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      {
        slug: 'halcyon',
        name: 'Halcyon',
        resources: [['stripe_account', 'acct_1Example', 'Halcyon']],
      },
    ]);
    setIsolation(true);
    const { user } = await first('crm', '/default/crm');
    await toStripe(user);
    await fillKey(user);
    expect(
      await screen.findByText(
        'Halcyon uses this Stripe account. An account belongs to one project.',
      ),
    ).toBeVisible();
  });

  it("does not touch another project's connection when it refuses the account", async () => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      {
        slug: 'halcyon',
        name: 'Halcyon',
        resources: [['stripe_account', 'acct_1Example', 'Halcyon']],
      },
    ]);
    setIsolation(true);
    const { user } = await first('crm', '/default/crm');
    addMockStripeConnection('acct_1Example', 'Halcyon');
    const before = structuredClone(currentMockConnections());
    const writes = watch();
    await toStripe(user);
    await fillKey(user);
    expect(await screen.findByText(/^Halcyon uses this Stripe account/)).toBeVisible();
    expect(writes).toEqual([]);
    expect(currentMockConnections()).toEqual(before);
  });

  it('refuses the account of an archived project before it writes anything', async () => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      {
        slug: 'old',
        name: 'Old shop',
        status: 'archived',
        resources: [['stripe_account', 'acct_1Example', 'Old shop']],
      },
    ]);
    setIsolation(true);
    const { user } = await first('crm', '/default/crm');
    const writes = watch();
    await toStripe(user);
    await fillKey(user);
    expect(await screen.findByText(/^Old shop uses this Stripe account/)).toBeVisible();
    expect(writes).toEqual([]);
  });

  it('is not held up by another project whose own setup broke off', async () => {
    seedProjects([
      { slug: 'default', name: 'Default' },
      {
        slug: 'halcyon',
        name: 'Halcyon',
        // Bound, but the last write, its Revenue source, never happened.
        resources: [['stripe_account', 'acct_9Halcyon', 'Halcyon']],
      },
    ]);
    setIsolation(true);
    const { user } = await first('crm', '/default/crm');
    addMockStripeConnection('acct_9Halcyon', 'Halcyon');
    await toStripe(user);
    await fillKey(user);
    expect(await heading('What do you sell?')).toBeVisible();
  });

  it('offers every account that no project uses, and a new one', async () => {
    const { user } = await first('crm-accounts');
    await toStripe(user);
    const list = await screen.findByRole('list', { name: 'Connected accounts' });
    expect(within(list).getAllByRole('listitem')).toHaveLength(2);
    await user.click(button('Connect another account'));
    expect(await screen.findByLabelText('Restricted key')).toBeVisible();
    await user.click(button('Use a connected account'));
    await user.click(
      await screen.findByRole('button', { name: 'Use it here: Stripe · Acme South' }),
    );
    expect(await heading('What do you sell?')).toBeVisible();
    expect(mockRevenue.status.sources.map((s) => s.stripe_account_id)).toEqual(['acct_2South']);
  });

  it('gives an administrator access to revenue first', async () => {
    mockState.grants = mockState.grants.filter((g) => g.data_class !== 'revenue');
    const { user } = await first('crm');
    await toStripe(user);
    expect(await screen.findByText('You need access to revenue first')).toBeVisible();
    expect(screen.queryByLabelText('Restricted key')).toBeNull();
    await user.click(button('Give me access'));
    // The page loads again, because access counts from its start, and goes on at this question.
    await waitFor(() => {
      expect(reloadPage).toHaveBeenCalledOnce();
    });
    unmountAsReload(cleanup);
    boot();
    await open('/crm');
    expect(await heading('Connect Stripe')).toBeVisible();
    expect(await screen.findByLabelText('Restricted key')).toBeVisible();
  });

  it('asks for a fresh sign-in when the server wants one', async () => {
    const { user } = await first('crm');
    server.use(
      http.post('/api/v1/integrations/connections\\:connect', () =>
        problem(403, 'step_up_required', 'Sign in again'),
      ),
    );
    await toStripe(user);
    await fillKey(user);
    expect(await screen.findByRole('link', { name: 'Sign in again' })).toBeVisible();
  });

  it('sends a project administrator to somebody who can, and goes on', async () => {
    const tom = MOCK_USERS[TOM]?.user.id ?? '';
    seedProjects([
      { slug: 'default', name: 'Default', members: [{ user_id: tom, role: 'admin' }] },
    ]);
    setIsolation(true);
    const { user } = await first('crm', '/default/crm', TOM);
    await toStripe(user);
    expect(await heading('Stripe is not connected yet')).toBeVisible();
    expect(screen.queryByLabelText('Restricted key')).toBeNull();
    expect(button('Copy link')).toBeVisible();
    await user.click(button('Continue'));
    expect(
      await screen.findByText('You type the value on each deal until Stripe is connected.'),
    ).toBeVisible();
  });
});

describe('setting it up again', () => {
  it('starts from what is saved, and closing changes nothing', async () => {
    startMockCrmSetup('crm-stripe');
    resetMockProjects();
    openMockModuleSetup('crm');
    boot();
    server.use(
      http.get('/api/v1/bootstrap', () =>
        HttpResponse.json({ ...mockBootstrap, ...mockProjectsBootstrap('', 'admin') }),
      ),
    );
    mockPricing.rule = {
      ...mockPricing.rule,
      mode: 'stripe',
      offer: [{ product_id: 'prod_seats' }],
      counted_field: { entity: 'company', key: 'seats' },
    };
    const { router } = await open('/crm?setup=1');
    const user = userEvent.setup();
    await heading('Where do deal values come from?');
    expect(card('Stripe prices')).toBeChecked();
    await user.click(button('Continue'));
    const group = await screen.findByRole('group', { name: 'Products a deal can use' });
    expect(within(group).getAllByRole('checkbox', { checked: true })).toHaveLength(1);
    expect(screen.getByLabelText('What does a quantity count?')).toHaveValue('company:seats');
    await user.click(button('Close'));
    expect(await crmIsOpen()).toBeVisible();
    expect(router.state.location.search).not.toHaveProperty('setup');
    expect(saved()).toEqual([]);
  });

  it.each([
    ['fail', () => problem(500, 'internal', 'No')],
    ['are slow', () => new Promise<never>(() => undefined)],
  ])('keeps the counted field when the fields %s', async (_, answer) => {
    startMockCrmSetup('crm-stripe');
    boot();
    server.use(http.get('/api/v1/crm/fields', answer));
    mockPricing.rule = {
      ...mockPricing.rule,
      mode: 'stripe',
      offer: [{ product_id: 'prod_seats' }],
      counted_field: { entity: 'company', key: 'seats' },
    };
    await open('/crm?setup=1');
    const user = userEvent.setup();
    await heading('Where do deal values come from?');
    await user.click(button('Continue'));
    await screen.findByRole('group', { name: 'Products a deal can use' });
    expect(screen.getByLabelText('What does a quantity count?')).toHaveValue('company:seats');
    await user.click(button('Continue'));
    expect(await heading('The CRM is ready')).toBeVisible();
    expect(saved()[0]?.pricing).toMatchObject({
      counted_field: { entity: 'company', key: 'seats' },
    });
  });

  it('goes back to typed values', async () => {
    startMockCrmSetup('crm-stripe');
    boot();
    mockPricing.rule = {
      ...mockPricing.rule,
      mode: 'stripe',
      offer: [{ product_id: 'prod_seats' }],
    };
    await open('/crm?setup=1');
    const user = userEvent.setup();
    await heading('Where do deal values come from?');
    await user.click(card('Typed on each deal'));
    await user.click(button('Continue'));
    expect(await heading('The CRM is ready')).toBeVisible();
    // What was offered stays for the day somebody chooses Stripe again.
    expect(saved()[0]?.pricing).toMatchObject({
      mode: 'manual',
      offer: [{ product_id: 'prod_seats' }],
    });
  });
});
