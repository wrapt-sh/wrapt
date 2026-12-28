import { cleanup, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import {
  mockEvent,
  mockParts,
  resetMockParts,
  startMockProductSetup,
  type MockProductSetupScenario,
} from '@/mocks/plugin-setup';
import {
  mockModuleSetup,
  mockProjectsBootstrap,
  openMockModuleSetup,
  resetMockProjects,
  seedProjects,
} from '@/mocks/projects';
import { mockWeb } from '@/mocks/web-analytics';
import { mockBootstrap } from '@/shell/mocks/user';
import { resetPassedSetups } from '@/shell/plugin-setup/use-pending-setup';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { runAxe } from '../axe';
import { unmountAsReload } from '../setup-reload';
import { open, queryClient, server, setupProductWorld } from './harness';

/** Product analytics' setup on first launch (PRD-15 section 5.5), over the real routes and the mock server. */
setupProductWorld();

const MAYA = 0;
const TOM = 1;

function reset() {
  localStorage.clear();
  resetMockProjects();
  resetMockParts();
  resetPassedSetups();
  resetProjects();
}
beforeEach(reset);
afterEach(reset);

function page(user = MAYA, url = '/product') {
  const entry = MOCK_USERS[user];
  if (entry === undefined) throw new Error('no such person');
  initProjects({ ...mockBootstrap, ...mockProjectsBootstrap(entry.user.id, entry.role) });
  return open(url, { user });
}

async function first(scenario: MockProductSetupScenario = 'product', user = MAYA) {
  startMockProductSetup(scenario);
  const view = await page(user);
  return { ...view, user: userEvent.setup() };
}

const heading = (name: string) => screen.findByRole('heading', { level: 2, name });
const button = (name: string) => screen.getByRole('button', { name });
const card = (name: string) => screen.getByRole('radio', { name: new RegExp(`^${name}`) });
const setup = () => mockModuleSetup('default', 'product');
const refresh = () => queryClient.invalidateQueries();
const app = () => mockWeb.admin.find((p) => p.kind === 'app');
const code = (name: string) => screen.getByLabelText(name).textContent;
/** The property routes are the Web mock's. */
const writesTo = (suffix: string) => mockWeb.writes.filter((w) => w.path.endsWith(suffix));

type User = ReturnType<typeof userEvent.setup>;

async function address(user: User, value = 'app.acme.example') {
  await user.type(await screen.findByLabelText('Address'), value);
}

async function toSources(user: User) {
  await address(user);
  await user.click(button('Continue'));
  await heading('Where do events come from?');
}

async function toEvent(user: User, from: 'The browser' | 'Your server' | 'Both' = 'Both') {
  await toSources(user);
  await user.click(card(from));
  await user.click(button('Continue'));
  if (from !== 'Your server') {
    await heading('Connect your app');
    await user.click(button('Continue'));
  }
  await heading('Send the first event');
}

describe('when Product analytics asks', () => {
  it('asks the first administrator who opens it, in place of the page', async () => {
    const { container } = await first();
    expect(await heading('Which app?')).toBeVisible();
    expect(screen.queryByText('There is no dashboard yet')).toBeNull();
    expect(button('Continue')).toBeDisabled();
    expect(await runAxe(container)).toEqual([]);
  });

  it.each(['app', 'server'] as const)('does not ask where an %s sends events', async (kind) => {
    openMockModuleSetup('product');
    mockWeb.admin = mockWeb.admin.filter((p) => p.kind === kind);
    await page();
    await waitFor(() => {
      expect(setup()).toBe('done');
    });
    expect(screen.queryByRole('heading', { name: 'Which app?' })).toBeNull();
  });

  it('is skipped from any question, and the empty page opens it again', async () => {
    const { user } = await first();
    await heading('Which app?');
    await user.click(button('Skip for now'));
    await user.click(await screen.findByRole('link', { name: 'Set up Product analytics' }));
    expect(setup()).toBe('skipped');
    expect(await heading('Which app?')).toBeVisible();
    expect(button('Close')).toBeVisible();
  });

  it('tells a member who can set it up', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    await first('product', TOM);
    expect(await screen.findByText('An administrator can set up Product analytics.')).toBeVisible();
    expect(screen.getByText('No data yet')).toBeVisible();
    expect(screen.queryByText('There is no dashboard yet')).toBeNull();
  });

  it('keeps a member on the page once events arrive', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    openMockModuleSetup('product');
    await page(TOM);
    expect(await screen.findByRole('group', { name: 'Metrics on this dashboard' })).toBeVisible();
    expect(screen.queryByText('No data yet')).toBeNull();
  });

  it('says how to add the parts of the server that are missing', async () => {
    const { user } = await first('product-off');
    expect(await heading('Product analytics needs one more part')).toBeVisible();
    expect(screen.getByText('wrapt server up --with-analytics')).toBeVisible();
    resetMockParts();
    await user.click(button('Check again'));
    expect(await heading('Which app?')).toBeVisible();
  });
});

describe('which app', () => {
  it('shares the people of the site when they are the same', async () => {
    const { user } = await first();
    await heading('Which app?');
    expect(screen.queryByText('Do its users also visit acme.example?')).toBeNull();
    await address(user, 'https://App.acme.example/login');
    expect(screen.getByText('Do its users also visit acme.example?')).toBeVisible();
    expect(card('Yes, the same people')).toBeChecked();
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(writesTo('/analytics/properties').map((w) => w.body)).toEqual([
      {
        slug: 'app-acme-example',
        name: 'app.acme.example',
        kind: 'app',
        namespace: 'acme',
        cookie_domain: 'acme.example',
        timezone: 'Europe/Berlin',
        hosts: [{ host: 'app.acme.example', environment: 'production' }],
      },
    ]);
  });

  it('keeps them apart when asked to', async () => {
    const { user } = await first();
    await address(user);
    await user.click(card('No, keep them apart'));
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(app()).toMatchObject({
      namespace: 'app-acme-example',
      cookie_domain: 'app.acme.example',
    });
  });

  it('lets the site share its visitors with the app when it did not yet', async () => {
    startMockProductSetup('product');
    for (const p of mockWeb.admin) delete p.cookie_domain;
    await page();
    await toSources(userEvent.setup());
    expect(mockWeb.admin.find((p) => p.slug === 'acme-site')?.cookie_domain).toBe('acme.example');
    expect(app()?.cookie_domain).toBe('acme.example');
  });

  it('does not ask about a site when there is none', async () => {
    const { user } = await first('product-alone');
    await address(user);
    expect(screen.queryByText(/Do its users also visit/)).toBeNull();
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(app()).toMatchObject({ slug: 'app-acme-example', namespace: 'app-acme-example' });
  });

  it('asks which site it is when there are several', async () => {
    startMockProductSetup('product');
    const [site] = mockWeb.admin;
    if (site === undefined) throw new Error('no site');
    mockWeb.admin.push({
      ...site,
      slug: 'north-site',
      name: 'North site',
      namespace: 'north',
      hosts: [{ host: 'north.example', environment: 'production' }],
    });
    await page();
    const user = userEvent.setup();
    await address(user);
    await user.selectOptions(
      screen.getByLabelText('Do its users also visit one of your sites?'),
      'north.example, the same people',
    );
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(app()?.namespace).toBe('north');
  });

  it('keeps the question open with the reason when the address is the site’s', async () => {
    const { user } = await first();
    await address(user, 'acme.example');
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'acme.example belongs to Acme site already.',
    );
    expect(await heading('Which app?')).toBeVisible();
    expect(app()).toBeUndefined();
  });

  it('does not ask again whose people they are once the app exists', async () => {
    const { user } = await first();
    await toSources(user);
    await user.click(button('Back'));
    expect(await screen.findByLabelText('Address')).toHaveValue('app.acme.example');
    expect(screen.queryByRole('radio', { name: /^Yes, the same people/ })).toBeNull();
    expect(
      screen.getByText('Its users and the visitors of acme.example are the same people.'),
    ).toBeVisible();
    await user.clear(screen.getByLabelText('Address'));
    await address(user, 'my.acme.example');
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(mockWeb.admin.filter((p) => p.kind === 'app')).toHaveLength(1);
    expect(app()).toMatchObject({
      name: 'my.acme.example',
      hosts: [{ host: 'my.acme.example', environment: 'production' }],
      cookie_domain: 'acme.example',
    });
  });
});

describe('where events come from', () => {
  it('recommends both, with the browser code and a key that is shown once', async () => {
    const { user, container } = await first();
    await toSources(user);
    expect(card('Both')).toBeChecked();
    await user.click(button('Continue'));
    await heading('Connect your app');
    expect(code('Tracker code')).toContain('data-mode="app"');
    expect(code('Tracker code')).toContain(app()?.browser_keys[0]?.key);
    expect(code('Forwarding rule')).toContain('app.acme.example/_hx/*');
    expect(screen.getByLabelText('Where does the app run?')).toBeVisible();
    await user.click(button('Continue'));
    await heading('Send the first event');
    expect(code('Browser code')).toBe("hx.track('report_created');");
    expect(screen.getByText(/^wk_app_acme_example_/)).toBeVisible();
    expect(screen.getByText(/^Shown once\./)).toHaveTextContent('send to https://wrapt.example.');
    expect(app()?.write_keys).toHaveLength(1);
    expect(await runAxe(container)).toEqual([]);
  });

  it('works with the browser alone and without a site, and shows no key then', async () => {
    const { user } = await first('product-alone');
    await toEvent(user, 'The browser');
    expect(screen.getByLabelText('Browser code')).toBeVisible();
    expect(screen.queryByText('Server key')).toBeNull();
    mockEvent('app-acme-example');
    await refresh();
    expect(await screen.findByText('First event received')).toBeVisible();
    await user.click(button('Open Product analytics'));
    expect(await screen.findByText('There is no dashboard yet')).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('needs no change to the app for events of a server', async () => {
    const { user } = await first();
    await toEvent(user, 'Your server');
    expect(screen.queryByLabelText('Browser code')).toBeNull();
    expect(screen.queryByLabelText('Consent call')).toBeNull();
    expect(screen.getByText('Server key')).toBeVisible();
  });

  it('says when events of the browser wait for a yes', async () => {
    const { user } = await first();
    await toEvent(user);
    expect(code('Consent call')).toBe('hx.consent({ analytics: true });');
    // The rules of a new app: France counts without cookies until somebody agrees.
    expect(
      screen.getByText(
        'In Europe, the UK and Switzerland the browser waits for this call. In France it counts without cookies until then. Elsewhere it counts at once.',
      ),
    ).toBeVisible();
    cleanup();
    reset();
    mockWeb.admin = mockWeb.admin.filter((p) => p.kind === 'web');
    startMockProductSetup('product-alone');
    mockParts.state = { ...mockParts.state, country: 'none' };
    await page();
    await toEvent(userEvent.setup());
    expect(screen.getByText(/cannot tell which country somebody is in/)).toBeVisible();
  });
});

describe('the first event', () => {
  it('waits, then shows its name', async () => {
    const { user } = await first();
    await toEvent(user);
    expect(await screen.findByText('Waiting for the first event')).toBeVisible();
    expect(screen.getByText('It shows here within a few seconds.')).toBeVisible();
    mockEvent('app-acme-example', '$consent');
    mockEvent('another-app');
    await refresh();
    expect(await screen.findByText('Waiting for the first event')).toBeVisible();
    mockEvent('app-acme-example', '$pageview');
    await refresh();
    expect(await screen.findByText('Page view · just now')).toBeVisible();
    mockEvent('app-acme-example', 'report_created');
    await refresh();
    expect(await screen.findByText('report_created · just now')).toBeVisible();
  });

  it('can be left for later', async () => {
    const { user } = await first();
    await toEvent(user);
    await user.click(button('I’ll do it later'));
    expect(await screen.findByText('There is no dashboard yet')).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('makes another key after the page loaded again, because the first is gone', async () => {
    const { user } = await first();
    await toEvent(user, 'Your server');
    unmountAsReload(cleanup);
    await page();
    expect(await heading('Send the first event')).toBeVisible();
    // Which events it is about is remembered too.
    expect(screen.queryByLabelText('Browser code')).toBeNull();
    expect(screen.queryByText(/^wk_/)).toBeNull();
    await userEvent.setup().click(button('Make a server key'));
    expect(await screen.findByText(/^wk_app_acme_example_/)).toBeVisible();
    expect(app()?.write_keys.map((k) => k.label)).toEqual(['default', 'setup']);
  });

  it('stays with the reason when no key can be made', async () => {
    const { user } = await first();
    await toEvent(user);
    unmountAsReload(cleanup);
    await page();
    server.use(
      http.post('/api/v1/analytics/properties/:slug/write-keys', () =>
        problem(500, 'internal', 'No'),
      ),
    );
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Make a server key' }));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(button('Make a server key')).toBeEnabled();
  });
});

describe('leaving and coming back', () => {
  it('asks again with the answers so far, although the app exists by now', async () => {
    const { user } = await first();
    await toEvent(user, 'The browser');
    cleanup();
    resetPassedSetups();
    await page();
    expect(await heading('Which app?')).toBeVisible();
    expect(screen.getByLabelText('Address')).toHaveValue('app.acme.example');
    const again = userEvent.setup();
    await again.click(button('Continue'));
    await heading('Where do events come from?');
    expect(card('The browser')).toBeChecked();
    expect(mockWeb.admin.filter((p) => p.kind === 'app')).toHaveLength(1);
  });
});

describe('set up again', () => {
  it('opens from the settings with the app that exists', async () => {
    openMockModuleSetup('product');
    const [cli] = mockWeb.admin.filter((p) => p.kind === 'app');
    if (cli) cli.hosts = [{ host: 'app.acme.example', environment: 'production' }];
    await page(MAYA, '/admin/product.product');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('link', { name: 'Set up again' }));
    expect(await heading('Which app?')).toBeVisible();
    expect(screen.getByLabelText('Address')).toHaveValue('app.acme.example');
    await user.click(button('Continue'));
    await heading('Where do events come from?');
    expect(mockWeb.writes).toEqual([]);
    expect(app()?.name).toBe('acme-app');
  });
});
