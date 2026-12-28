import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import {
  mockParts,
  mockVisit,
  resetMockParts,
  startMockWebSetup,
  type MockWebSetupScenario,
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
import { open, queryClient, server, setupWebWorld, writesTo } from './harness';

/** Web analytics' setup on first launch (PRD-15 section 5.5), over the real routes and the mock server. */
setupWebWorld();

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

function page(user = MAYA, url = '/web', features = ['web.enabled', 'threads.enabled']) {
  const entry = MOCK_USERS[user];
  if (entry === undefined) throw new Error('no such person');
  initProjects({ ...mockBootstrap, ...mockProjectsBootstrap(entry.user.id, entry.role) });
  return open(url, { user, features });
}

async function first(scenario: MockWebSetupScenario = 'web', user = MAYA) {
  startMockWebSetup(scenario);
  const view = await page(user);
  return { ...view, user: userEvent.setup() };
}

const heading = (name: string) => screen.findByRole('heading', { level: 2, name });
const button = (name: string) => screen.getByRole('button', { name });
const card = (name: string) => screen.getByRole('radio', { name: new RegExp(`^${name}`) });
const setup = () => mockModuleSetup('default', 'web');
const refresh = () => queryClient.invalidateQueries();
const site = () => mockWeb.admin[0];
const code = (name: string) => screen.getByLabelText(name).textContent;

type User = ReturnType<typeof userEvent.setup>;

async function address(user: User, value = 'https://Acme.example/pricing') {
  await user.type(await screen.findByLabelText('Address'), value);
}

async function toRules(user: User) {
  await address(user);
  await user.click(button('Continue'));
  await heading('When may we measure?');
}

async function toConnect(user: User, choice?: string) {
  await toRules(user);
  if (choice !== undefined) await user.click(card(choice));
  await user.click(button('Continue'));
  await heading('Connect your site');
}

async function toVisit(user: User, choice?: string) {
  await toConnect(user, choice);
  await user.click(button('Continue'));
  await heading('Connect your cookie banner');
}

describe('when Web analytics asks', () => {
  it('asks the first administrator who opens it, in place of the page', async () => {
    const { container } = await first();
    expect(await heading('Which site?')).toBeVisible();
    expect(screen.queryByText('No website property exists yet.')).toBeNull();
    expect(button('Continue')).toBeDisabled();
    expect(await runAxe(container)).toEqual([]);
  });

  it('does not ask where a site exists, and remembers that', async () => {
    openMockModuleSetup('web');
    await page();
    expect(await screen.findByRole('navigation', { name: 'Web analytics sections' })).toBeVisible();
    await waitFor(() => {
      expect(setup()).toBe('done');
    });
  });

  it('asks where only an app exists', async () => {
    openMockModuleSetup('web');
    mockWeb.admin = mockWeb.admin.filter((p) => p.kind !== 'web');
    mockWeb.properties = mockWeb.properties.filter((p) => p.kind !== 'web');
    await page();
    expect(await heading('Which site?')).toBeVisible();
  });

  it('opens the page when it cannot tell whether a site exists', async () => {
    startMockWebSetup('web');
    server.use(http.get('/api/v1/analytics/properties', () => problem(500, 'internal', 'No')));
    await page();
    expect(await screen.findByRole('link', { name: 'Set up Web analytics' })).toBeVisible();
    expect(setup()).toBeUndefined();
  });

  it('is skipped from any question, and the empty page opens it again', async () => {
    const { user } = await first();
    await heading('Which site?');
    await user.click(button('Skip for now'));
    await user.click(await screen.findByRole('link', { name: 'Set up Web analytics' }));
    expect(setup()).toBe('skipped');
    expect(await heading('Which site?')).toBeVisible();
    expect(button('Close')).toBeVisible();
  });

  it('tells a member who can set it up', async () => {
    seedProjects([{ slug: 'default', name: 'Default' }]);
    await first('web', TOM);
    expect(await screen.findByText('No data yet')).toBeVisible();
    expect(screen.getByText('An administrator can set up Web analytics.')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Set up Web analytics' })).toBeNull();
  });
});

describe('without the parts of the server', () => {
  it('says how to add the collector and goes on when it is there', async () => {
    startMockWebSetup('web');
    mockParts.state = { ...mockParts.state, collector: 'off' };
    const { container } = await page();
    const user = userEvent.setup();
    expect(await heading('Web analytics needs one more part')).toBeVisible();
    expect(screen.getByText('wrapt server up --with-analytics')).toBeVisible();
    expect(await runAxe(container)).toEqual([]);
    resetMockParts();
    await user.click(button('Check again'));
    expect(await heading('Which site?')).toBeVisible();
  });

  it('names the buckets that the file storage lacks', async () => {
    await first('web-buckets');
    expect(await heading('Web analytics needs two storage buckets')).toBeVisible();
    expect(code('Buckets')).toMatch(/-analytics-raw\n.*-analytics-pii/);
    expect(screen.queryByText('wrapt server up --with-analytics')).toBeNull();
  });

  it('says that the server looks for the buckets only when it starts', async () => {
    const { user } = await first('web-buckets');
    await heading('Web analytics needs two storage buckets');
    expect(screen.getByText(/it looks for them only when it starts/)).toBeVisible();
    expect(code('Restart command')).toBe('wrapt server down\nwrapt server up');
    await user.click(button('Check again'));
    expect(
      await screen.findByText('Not there yet. Did the server start again after you made them?'),
    ).toBeVisible();
    mockParts.state = { ...mockParts.state, collector: 'ready' };
    await user.click(button('Check again'));
    expect(await heading('Which site?')).toBeVisible();
  });

  it('does not wait for the part that calculates revenue', async () => {
    startMockWebSetup('web');
    mockParts.state = { ...mockParts.state, revenue: 'missing' };
    await page();
    expect(await heading('Which site?')).toBeVisible();
  });

  it('can be skipped', async () => {
    const { user } = await first('web-off');
    await heading('Web analytics needs one more part');
    await user.click(button('Skip for now'));
    expect(await screen.findByRole('link', { name: 'Set up Web analytics' })).toBeVisible();
    expect(setup()).toBe('skipped');
  });
});

describe('which site', () => {
  it('creates the site with its address, name, time zone and the cookie of its domain', async () => {
    const { user } = await first();
    await heading('Which site?');
    expect(screen.queryByLabelText('Name')).toBeNull();
    await address(user, 'https://www.Acme.example/pricing');
    expect(screen.getByLabelText('Name')).toHaveAttribute('placeholder', 'www.acme.example');
    await user.type(screen.getByLabelText('Name'), 'Acme site');
    await user.selectOptions(screen.getByLabelText('Time zone of the reports'), 'Europe/London');
    await user.click(button('Continue'));
    await heading('When may we measure?');
    expect(writesTo('/analytics/properties').map((w) => w.body)).toEqual([
      {
        slug: 'acme-example',
        name: 'Acme site',
        kind: 'web',
        timezone: 'Europe/London',
        cookie_domain: 'acme.example',
        hosts: [{ host: 'www.acme.example', environment: 'production' }],
      },
    ]);
  });

  it('uses the address as the name when none is typed', async () => {
    const { user } = await first();
    await toRules(user);
    expect(site()?.name).toBe('acme.example');
  });

  it('keeps the question open with the reason when the server refuses it', async () => {
    startMockWebSetup('web');
    server.use(
      http.post('/api/v1/analytics/properties', () =>
        problem(422, 'validation_failed', 'Validation failed', {
          errors: [{ pointer: '/hosts/0/host', code: 'invalid', message: 'Use a host name.' }],
        }),
      ),
    );
    await page();
    const user = userEvent.setup();
    await address(user);
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Use a host name.');
    expect(await heading('Which site?')).toBeVisible();
    expect(mockWeb.admin).toEqual([]);
  });

  it('says whose address it is already, also in another project', async () => {
    openMockModuleSetup('web');
    mockWeb.admin = mockWeb.admin
      .filter((p) => p.kind === 'web')
      .map((p) => ({ ...p, kind: 'app' as const, name: 'Acme app' }));
    mockWeb.properties = [];
    await page();
    const user = userEvent.setup();
    await address(user);
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'acme.example belongs to Acme app already. An address can only be used once.',
    );
    expect(writesTo('/analytics/properties')).toEqual([]);
  });

  it('changes the site it made when the person comes back to the question', async () => {
    const { user } = await first();
    await toRules(user);
    await user.click(button('Back'));
    const field = await screen.findByLabelText('Address');
    expect(field).toHaveValue('acme.example');
    await user.clear(field);
    await user.type(field, 'shop.acme.example');
    await user.click(button('Continue'));
    await heading('When may we measure?');
    expect(mockWeb.admin).toHaveLength(1);
    expect(site()?.hosts).toEqual([{ host: 'shop.acme.example', environment: 'production' }]);
    expect(site()?.cookie_domain).toBe('shop.acme.example');
  });

  it('writes nothing when nothing changed', async () => {
    const { user } = await first();
    await toRules(user);
    await user.click(button('Back'));
    await heading('Which site?');
    const before = mockWeb.writes.length;
    await user.click(button('Continue'));
    await heading('When may we measure?');
    expect(mockWeb.writes).toHaveLength(before);
  });
});

describe('when we may measure', () => {
  it('keeps the policy a new site has when people are asked where it is required', async () => {
    const { user } = await first();
    await toRules(user);
    expect(card('Ask first where it is required')).toBeChecked();
    expect(screen.getByText('This is a starting point, not legal advice.')).toBeVisible();
    await user.click(button('Continue'));
    await heading('Connect your site');
    expect(writesTo('/consent-policies')).toEqual([]);
    expect(site()?.consent_policy).toMatchObject({
      default_mode: 'full',
      modes: { EEA: 'consent_required', FR: 'exempt_measurement' },
    });
  });

  it('asks everybody first', async () => {
    const { user } = await first();
    await toConnect(user, 'Ask everybody first');
    expect(site()?.consent_policy).toMatchObject({ default_mode: 'consent_required', modes: {} });
  });

  it('goes back to asking where it is required', async () => {
    const { user } = await first();
    await toConnect(user, 'Ask everybody first');
    await user.click(button('Back'));
    expect(await screen.findByRole('radio', { name: /^Ask everybody first/ })).toBeChecked();
    await user.click(card('Ask first where it is required'));
    await user.click(button('Continue'));
    await heading('Connect your site');
    expect(site()?.consent_policy).toMatchObject({
      default_mode: 'full',
      modes: {
        CH: 'consent_required',
        EEA: 'consent_required',
        FR: 'exempt_measurement',
        UK: 'consent_required',
      },
    });
  });

  it('cannot ask by country on a server that cannot tell it', async () => {
    const { user } = await first('web-no-country');
    await toRules(user);
    expect(card('Ask first where it is required')).toBeDisabled();
    expect(card('Ask everybody first')).toBeChecked();
    expect(
      screen.getByText(
        'This server cannot tell which country a visitor is in, so rules by country are not available.',
      ),
    ).toBeVisible();
    await user.click(button('Continue'));
    await heading('Connect your site');
    expect(site()?.consent_policy.default_mode).toBe('consent_required');
  });

  it('starts own rules with asking everybody and opens the settings at the end', async () => {
    const { user, router } = await first();
    await toVisit(user, 'My own rules');
    expect(site()?.consent_policy).toMatchObject({ default_mode: 'consent_required', modes: {} });
    await user.click(button('Set my own rules'));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/web.web');
    });
    expect(router.state.location.search).toMatchObject({ property: 'acme-example' });
    expect(setup()).toBe('done');
  });

  it('keeps the question open when the rules cannot be saved', async () => {
    const { user } = await first();
    await toRules(user);
    server.use(
      http.post('/api/v1/analytics/properties/:slug/consent-policies', () =>
        problem(503, 'service_unavailable', 'No'),
      ),
    );
    await user.click(card('Ask everybody first'));
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(await heading('When may we measure?')).toBeVisible();
  });
});

describe('connecting the site', () => {
  it('shows the rule for the host and the tag with the key of the site', async () => {
    const { user, container } = await first();
    await toConnect(user);
    expect(code('Forwarding rule')).toContain('A Worker on the route acme.example/_hx/*');
    expect(code('Forwarding rule')).toContain('https://wrapt.example');
    expect(screen.getByText(/We have not tested it ourselves/)).toBeVisible();
    await user.selectOptions(screen.getByLabelText('Where does the site run?'), 'nginx');
    expect(code('Forwarding rule')).toContain('proxy_pass https://wrapt.example;');
    expect(code('Forwarding rule')).toContain('X-Wrapt-Site-Host acme.example;');
    expect(screen.queryByText(/We have not tested it ourselves/)).toBeNull();
    expect(screen.getByText(/caches everything/)).toBeVisible();
    expect(code('Tracker code')).toContain(site()?.browser_keys[0]?.key);
    expect(await runAxe(container)).toEqual([]);
  });

  it('says that visits can only come from here when the server is not public', async () => {
    const { user } = await first('web-private');
    await toConnect(user);
    expect(screen.getByText(/only visits from this computer or your network/)).toBeVisible();
    await user.selectOptions(screen.getByLabelText('Where does the site run?'), 'caddy');
    expect(code('Forwarding rule')).toContain('reverse_proxy http://127.0.0.1:18080 {');
  });

  it('opens a new thread with the text filled in, and goes on where it was', async () => {
    const { user, router } = await first();
    await toConnect(user);
    await user.selectOptions(screen.getByLabelText('Where does the site run?'), 'nginx');
    await user.click(await screen.findByRole('button', { name: 'Ask an agent to do it' }));
    const box = await screen.findByRole('textbox', { name: 'Describe the work' });
    expect(router.state.location.pathname).toBe('/');
    expect((box as HTMLTextAreaElement).value).toContain('Connect the site acme.example to Wrapt');
    expect((box as HTMLTextAreaElement).value).toContain('proxy_pass https://wrapt.example;');
    await router.navigate({ to: '/web' });
    expect(await heading('Connect your site')).toBeVisible();
  });

  it('does not offer an agent where nobody can start a thread', async () => {
    startMockWebSetup('web');
    await page(MAYA, '/web', ['web.enabled']);
    const user = userEvent.setup();
    await toConnect(user);
    expect(screen.queryByRole('button', { name: 'Ask an agent to do it' })).toBeNull();
  });
});

describe('the first visit', () => {
  it('waits for a yes, then shows the page and country, and opens the page', async () => {
    const { user, container } = await first();
    await toVisit(user, 'Ask everybody first');
    expect(code('Consent call')).toBe('hx.consent({ analytics: true });');
    expect(await screen.findByText('Waiting for the first visit')).toBeVisible();
    expect(screen.getByText('Open acme.example and accept the cookie banner.')).toBeVisible();
    expect(button('I’ll do it later')).toBeVisible();
    // What waits for an answer is not a visit yet.
    mockVisit({ event: '$consent' });
    await refresh();
    expect(await screen.findByText('Waiting for the first visit')).toBeVisible();
    mockVisit({ path: '/pricing', country: 'DE' });
    await refresh();
    expect(await screen.findByText('First visit received')).toBeVisible();
    expect(screen.getByText('/pricing · Germany · just now')).toBeVisible();
    expect(screen.getByRole('link', { name: 'IP Geolocation by DB-IP' })).toHaveAttribute(
      'href',
      'https://db-ip.com',
    );
    expect(await runAxe(container)).toEqual([]);
    await user.click(button('Open Web analytics'));
    expect(await screen.findByRole('navigation', { name: 'Web analytics sections' })).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('names DB-IP only when its table is the one in use', async () => {
    const { user } = await first();
    mockWeb.countrySource = 'other';
    await toVisit(user);
    mockVisit();
    await refresh();
    expect(await screen.findByText('/pricing · Germany · just now')).toBeVisible();
    expect(screen.getByText(/^Not your country\?/)).toBeVisible();
    expect(screen.queryByRole('link', { name: 'IP Geolocation by DB-IP' })).toBeNull();
  });

  it('says that the country is unknown and where to look', async () => {
    const { user } = await first();
    await toVisit(user);
    mockVisit({ path: '/', country: 'ZZ' });
    await refresh();
    expect(await screen.findByText('/ · country unknown · just now')).toBeVisible();
    expect(screen.getByText(/Check that the forwarding rule names the visitor/)).toBeVisible();
  });

  it('follows the newest visit, for a rule that was corrected', async () => {
    const { user } = await first();
    await toVisit(user);
    mockVisit({ country: 'ZZ' });
    mockVisit({ path: '/docs', country: 'FR' });
    await refresh();
    expect(await screen.findByText('/docs · France · just now')).toBeVisible();
    expect(screen.getByText('Latest visit')).toBeVisible();
  });

  it('can be left for later', async () => {
    const { user } = await first();
    await toVisit(user);
    await user.click(button('I’ll do it later'));
    expect(await screen.findByRole('navigation', { name: 'Web analytics sections' })).toBeVisible();
    expect(setup()).toBe('done');
  });

  it('keeps waiting while visits cannot be read', async () => {
    const { user } = await first();
    server.use(
      http.get('/api/v1/web/properties/:property/live', () => problem(503, 'unavailable', 'No')),
    );
    await toVisit(user);
    expect(await screen.findByText('Wrapt cannot read the visits right now.')).toBeVisible();
    expect(button('I’ll do it later')).toBeEnabled();
  });
});

describe('leaving and coming back', () => {
  it('goes on at the same question after the page loads again', async () => {
    const { user } = await first();
    await toConnect(user, 'Ask everybody first');
    unmountAsReload(cleanup);
    await page();
    expect(await heading('Connect your site')).toBeVisible();
    await userEvent.setup().click(button('Back'));
    expect(await screen.findByRole('radio', { name: /^Ask everybody first/ })).toBeChecked();
  });

  it('asks again with the answers so far, although the site exists by now', async () => {
    const { user } = await first();
    await toConnect(user);
    cleanup();
    resetPassedSetups();
    await page();
    expect(await heading('Which site?')).toBeVisible();
    expect(screen.getByLabelText('Address')).toHaveValue('acme.example');
    expect(setup()).toBeUndefined();
  });

  it('does not ask somebody else about a site that exists', async () => {
    const { user } = await first();
    await toConnect(user);
    cleanup();
    localStorage.clear();
    resetPassedSetups();
    await page();
    expect(await screen.findByRole('navigation', { name: 'Web analytics sections' })).toBeVisible();
  });
});

describe('set up again', () => {
  it('opens from the settings with the current answers and changes only what was changed', async () => {
    openMockModuleSetup('web');
    await page(MAYA, '/admin/web.web?property=acme-site');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('link', { name: 'Set up again' }));
    expect(await heading('Which site?')).toBeVisible();
    expect(screen.getByLabelText('Address')).toHaveValue('acme.example');
    expect(screen.getByLabelText('Name')).toHaveValue('Acme site');
    expect(screen.getByLabelText('Time zone of the reports')).toHaveValue('Europe/Berlin');
    await user.clear(screen.getByLabelText('Name'));
    await user.type(screen.getByLabelText('Name'), 'Acme');
    await user.click(button('Continue'));
    await heading('When may we measure?');
    // The staging host and the slug stay.
    expect(mockWeb.admin.find((p) => p.slug === 'acme-site')).toMatchObject({
      name: 'Acme',
      hosts: [
        { host: 'acme.example', environment: 'production' },
        { host: 'staging.acme.example', environment: 'staging' },
      ],
    });
    // Its rules are neither of the two that are offered.
    expect(card('My own rules')).toBeChecked();
    await user.click(button('Continue'));
    await heading('Connect your site');
    expect(writesTo('/consent-policies')).toEqual([]);
    await user.click(button('Continue'));
    expect(await screen.findByText('Latest visit')).toBeVisible();
    await user.click(button('Open Web analytics'));
    expect(await screen.findByRole('navigation', { name: 'Web analytics sections' })).toBeVisible();
  });

  it('leaves the cookie banner out when the rules never wait for an answer', async () => {
    for (const p of [...mockWeb.admin, ...mockWeb.properties])
      Object.assign(p.consent_policy, { default_mode: 'full', modes: {} });
    openMockModuleSetup('web');
    await page(MAYA, '/web?setup=1');
    const user = userEvent.setup();
    await heading('Which site?');
    for (const name of ['When may we measure?', 'Connect your site', 'Open your site once']) {
      await user.click(button('Continue'));
      await heading(name);
    }
    expect(screen.queryByLabelText('Consent call')).toBeNull();
    expect(await screen.findByText('Latest visit')).toBeVisible();
  });
});

describe('where countries are shown', () => {
  const panel = () => screen.findByRole('region', { name: 'Countries' });

  it('names the source of the countries when it is the table that came with the server', async () => {
    mockWeb.countrySource = 'db_ip';
    await page(TOM);
    expect(
      await within(await panel()).findByRole('link', { name: 'IP Geolocation by DB-IP' }),
    ).toHaveAttribute('href', 'https://db-ip.com');
  });

  it.each(['other', 'none', undefined] as const)('names nobody when it is %s', async (source) => {
    mockWeb.countrySource = source;
    await page(TOM);
    expect(await within(await panel()).findByText('Germany')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'IP Geolocation by DB-IP' })).toBeNull();
  });
});
