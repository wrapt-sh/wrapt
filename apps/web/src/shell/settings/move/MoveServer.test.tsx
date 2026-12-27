import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation, setAppLocation } from '@/boot/location';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { MOCK_MOVE_KEY, RESUME_SERVER, resetMockMove } from '@/mocks/move';
import { endMockSession, resetMockState } from '@/mocks/state';
import { downloadBlob } from '@/shell/download';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { moveStore } from '@/shell/system/move-store';
import { MOVE_SERVER_POLL_MS } from './queries';

vi.mock('@/shell/download', () => ({ downloadBlob: vi.fn() }));

/**
 * Settings > Move Wrapt, the first state and what follows it (OV4g, ADR-0125): "Where should
 * Wrapt go?", the four server forms, the progress of a server being made, the way back to a
 * computer, the checks' additions, and the reconnect list after a move. They run against the
 * move mock (`src/mocks/move.ts`); the scenario is the storage key `wrapt.mock.move`.
 */

const server = setupServer(...handlers);
const requests: { method: string; url: string; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: new URL(request.url).pathname, body });
      });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  resetMockMove();
  signed = signInMock(0);
  requests.length = 0;
  vi.mocked(downloadBlob).mockClear();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  moveStore.getState().setMove({ state: 'normal' });
  setAppLocation(undefined);
  vi.restoreAllMocks();
  setDataLayer(undefined);
  localStorage.clear();
  resetMockMove();
});

const BASE = '/api/v1/admin/move';
const SERVER_ID = '0198a1c4-0000-7000-8000-0000000000f2';
const DOMAIN = 'wrapt.northwind.example';
const writes = () => requests.filter((r) => r.method !== 'GET');
const writeUrls = () => writes().map((r) => r.url);
const lastBody = () => JSON.parse(writes().at(-1)?.body ?? '{}') as Record<string, unknown>;

async function open(scenario: string, role: 'admin' | 'member' = 'admin') {
  localStorage.setItem(MOCK_MOVE_KEY, scenario);
  resetMockMove();
  const view = await renderShell('/settings/move', { role, api: signed.api });
  await screen.findByRole('heading', { level: 2, name: 'Move Wrapt' });
  return view;
}

type User = ReturnType<typeof userEvent.setup>;

/** Picks a card of "Where should Wrapt go?" and presses Continue. */
async function choose(user: User, title: string) {
  await user.click(await screen.findByRole('radio', { name: title }));
  await user.click(screen.getByRole('button', { name: 'Continue' }));
}

/** The DigitalOcean form with the domain typed and the sizes loaded. */
async function doForm(scenario: string, domain = DOMAIN) {
  const user = userEvent.setup();
  await open(scenario);
  await choose(user, 'DigitalOcean');
  await screen.findByRole('option', { name: /s-2vcpu-4gb/ });
  await user.type(screen.getByLabelText('Domain name'), domain);
  return user;
}

const step = (name: RegExp) => screen.getByRole('heading', { level: 4, name });
const stepItem = (name: RegExp) => step(name).closest('li');

/** The line under a step's title (the mockup's muted text), or null when the step has none. */
const lineOf = (name: RegExp): string | null => {
  const next = step(name).nextElementSibling;
  return next instanceof HTMLDivElement && !next.hasAttribute('role') ? next.textContent : null;
};

/** The five steps of a DigitalOcean server, in order (mockup `mvsCreating`). */
const DO_STEPS = [
  /^Creating the server/,
  /^Installing Wrapt/,
  /^Point /,
  /^Getting a certificate/,
  /^Ready to receive/,
] as const;
const doLines = () => DO_STEPS.map((name) => lineOf(name));

/** What each step says while the server is set up, done or still to come (mockup `mvsCreating`). */
const DO_LINES = [
  'DigitalOcean is creating a server named wrapt-home.',
  'Docker and Wrapt are installed on it. A few minutes.',
  'Add an A record for each name at your DNS provider; the second name serves files. Wrapt checks them every few seconds.',
  `The server asks for a certificate for ${DOMAIN}.`,
  'The server checks that it is new and empty.',
];

/** Opens Settings > Move Wrapt on the remembered server of a `server-*` scenario. */
async function resume(scenario: string) {
  localStorage.setItem('wrapt.move.server', RESUME_SERVER);
  await open(scenario);
}

describe('Where should Wrapt go?', () => {
  it('offers the server choices, with A paired machine open', async () => {
    await open('connect');
    const group = await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' });
    const names = within(group)
      .getAllByRole('radio')
      .map((r) => r.getAttribute('aria-labelledby'))
      .map((id) => document.getElementById(id ?? '')?.textContent);
    expect(names).toEqual([
      'DigitalOcean',
      'AWS',
      'Kubernetes',
      'Your own server',
      'A server you already set up',
      'A paired machine',
    ]);
    expect(within(group).getByRole('radio', { name: 'A paired machine' })).toBeEnabled();
    expect(within(group).queryByText('Coming later')).toBeNull();
    expect(within(group).getByRole('radio', { name: 'DigitalOcean' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
  });

  it('says why each server choice is off when the server files are not set up', async () => {
    await open('where-not-set-up');
    const reason =
      'Not set up on this server: the operator still has to say where the Wrapt server files come from.';
    await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' });
    for (const title of [
      'DigitalOcean',
      'AWS',
      'Kubernetes',
      'Your own server',
      'A paired machine',
    ]) {
      expect(screen.getByRole('radio', { name: title })).toBeDisabled();
    }
    expect(screen.getAllByText(reason)).toHaveLength(5);
    expect(screen.getAllByText('Not available')).toHaveLength(5);
    expect(screen.getByRole('radio', { name: 'A server you already set up' })).toBeEnabled();
  });

  it('on a server offers To a computer and A server you already set up only', async () => {
    await open('where-server');
    await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' });
    expect(screen.getAllByRole('radio')).toHaveLength(2);
    expect(screen.getByRole('radio', { name: 'To a computer' })).toBeEnabled();
    expect(screen.getByRole('radio', { name: 'A server you already set up' })).toBeEnabled();
    expect(screen.getByText(/This Wrapt runs on a server/)).toBeVisible();
    expect(screen.queryByRole('radio', { name: 'DigitalOcean' })).toBeNull();
  });

  it('tells a member that only an administrator can move Wrapt, and asks the server nothing', async () => {
    await open('where-server', 'member');
    expect(screen.getByText('Only an administrator can move Wrapt.')).toBeVisible();
    expect(requests.filter((r) => r.url.startsWith(BASE))).toEqual([]);
  });
});

describe('A server you already set up', () => {
  it('has Back, and sends home_network only for a private https address', async () => {
    const user = userEvent.setup();
    await open('connect');
    await choose(user, 'A server you already set up');
    await user.click(screen.getByRole('button', { name: 'Back' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    await choose(user, 'A server you already set up');
    const tick = screen.getByRole('checkbox', { name: 'This server is on my home network' });
    await user.click(tick);
    await user.type(
      screen.getByLabelText('Setup link from the server'),
      'https://wrapt-box.local/setup#token=wsetup_example',
    );
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByText('Sign-in at the new address')).toBeVisible();
    expect(lastBody()).toEqual({
      setup_link: 'https://wrapt-box.local/setup#token=wsetup_example',
      home_network: true,
    });
  });

  it('leaves home_network out for a public address, ticked or not', async () => {
    const user = userEvent.setup();
    await open('connect');
    await choose(user, 'A server you already set up');
    await user.click(screen.getByRole('checkbox', { name: 'This server is on my home network' }));
    await user.type(
      screen.getByLabelText('Setup link from the server'),
      `https://${DOMAIN}/setup#token=wsetup_example`,
    );
    expect(screen.getByText(/applies only to an https address on your own network/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByText('Sign-in at the new address')).toBeVisible();
    expect(lastBody()).toEqual({ setup_link: `https://${DOMAIN}/setup#token=wsetup_example` });
  });
});

describe('DigitalOcean', () => {
  it('shows the account, region, size with its price and the Recommended chip, and the Address section', async () => {
    const user = userEvent.setup();
    await open('connect');
    await choose(user, 'DigitalOcean');
    const account = await screen.findByLabelText('Account');
    expect(
      within(account).getByRole('option', { name: /^Company account: Northwind/ }),
    ).toBeVisible();
    expect(within(account).getByRole('option', { name: /^Your account: ada/ })).toBeVisible();
    expect(within(account).getByRole('option', { name: 'Connect DigitalOcean…' })).toBeVisible();
    const small = await screen.findByRole('option', { name: /s-2vcpu-4gb/ });
    expect(small).toHaveAttribute('aria-selected', 'true');
    expect(within(small).getByText('$24 a month')).toBeVisible();
    expect(within(small).getByText('Recommended')).toBeVisible();
    expect(within(small).getByText(/Holds this Wrapt’s 9\.6 GB with room to grow/)).toBeVisible();
    expect(screen.getByRole('option', { name: /s-8vcpu-16gb/ })).toBeVisible();
    // Address: own domain, home network only is for Your own server, wrapt.sh comes later.
    expect(screen.getByRole('radio', { name: 'Your own domain' })).toBeChecked();
    expect(screen.getByRole('radio', { name: 'Home network only' })).toBeDisabled();
    expect(
      screen.getByText('Only for a server on your home network: choose Your own server.'),
    ).toBeVisible();
    expect(screen.getByRole('radio', { name: 'A free name on wrapt.sh' })).toBeDisabled();
    expect(screen.getByText('Coming later')).toBeVisible();
  });

  it('creates the server with the choices and shows its progress', async () => {
    const user = await doForm('server-creating');
    await user.click(screen.getByRole('option', { name: /s-4vcpu-8gb/ }));
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/servers`]);
    expect(lastBody()).toEqual({
      provider: 'digitalocean',
      name: 'wrapt-home',
      region: 'nyc3',
      size: 's-4vcpu-8gb',
      connection: '0198a1c4-0000-7000-8000-0000000000d1',
      address: { kind: 'domain', host: DOMAIN },
    });
    expect(
      await screen.findByText('DigitalOcean is creating a server named wrapt-home.'),
    ).toBeVisible();
    expect(localStorage.getItem('wrapt.move.server')).toBe(SERVER_ID);
  });

  it('asks for a name in the name rule and a domain before it sends anything', async () => {
    const user = userEvent.setup();
    await open('connect');
    await choose(user, 'DigitalOcean');
    await screen.findByRole('option', { name: /s-2vcpu-4gb/ });
    await user.type(screen.getByLabelText('Name'), 'Bad Name');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByText(/Use lowercase letters, digits and dashes/)).toBeVisible();
    await user.clear(screen.getByLabelText('Name'));
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByText(/Type the domain name the server will answer at/)).toBeVisible();
    expect(writes()).toEqual([]);
  });

  it('says in plain words that an address is not valid (move_address_invalid)', async () => {
    const user = await doForm('connect', 'invalid.example');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('That address is not valid.');
  });

  it('says in plain words that the server name is taken', async () => {
    const user = await doForm('connect');
    await user.type(screen.getByLabelText('Name'), 'taken');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'A server with that name exists. Choose another name.',
    );
  });

  it('connects an account for the company or for the person, and returns to this page', async () => {
    const user = userEvent.setup();
    const location = createFakeLocation('/settings/move');
    setAppLocation(location);
    server.use(
      http.post('/api/v1/integrations/connections\\:connect', () =>
        HttpResponse.json(
          { authorize_url: 'https://cloud.digitalocean.example/v1/oauth/authorize?state=x' },
          { status: 202 },
        ),
      ),
    );
    await open('do-no-account');
    await choose(user, 'DigitalOcean');
    const account = await screen.findByLabelText('Account');
    await waitFor(() => {
      expect(account).toHaveValue('connect');
    });
    expect(screen.getByRole('button', { name: 'For the company' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(screen.getByRole('button', { name: 'Just for me' }));
    expect(screen.getByText(/Only you can use this account/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Connect DigitalOcean' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([
        {
          kind: 'assign',
          url: 'https://cloud.digitalocean.example/v1/oauth/authorize?state=x',
        },
      ]);
    });
    expect(lastBody()).toEqual({
      provider: 'digitalocean',
      scope_kind: 'user',
      return_to: '/settings/move',
    });
  });

  it('comes back from the DigitalOcean sign-in on the form, with the new account chosen', async () => {
    const connection = '0198a1c4-0000-7000-8000-0000000000d2';
    setAppLocation(
      createFakeLocation(
        `/settings/move?oauth=connected&provider=digitalocean&connection=${connection}`,
      ),
    );
    await open('connect');
    expect(await screen.findByRole('heading', { name: 'DigitalOcean' })).toBeVisible();
    await waitFor(() => {
      expect(screen.getByLabelText('Account')).toHaveValue(connection);
    });
  });

  it('says when the DigitalOcean sign-in did not connect', async () => {
    setAppLocation(createFakeLocation('/settings/move?oauth=failed&provider=digitalocean'));
    await open('connect');
    expect(await screen.findByText(/DigitalOcean was not connected/)).toBeVisible();
  });
});

describe('Creating the server', () => {
  it.each([
    ['server-creating', 0],
    ['server-installing', 1],
    ['server-dns', 2],
    ['server-tls', 3],
    ['server-answering', 4],
  ] as const)('%s: shows the step it is at', async (scenario, at) => {
    const user = await doForm(scenario);
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
    expect(DO_STEPS.map((name) => stepItem(name)?.getAttribute('data-status'))).toEqual(
      [0, 1, 2, 3, 4].map((i) => (i < at ? 'done' : i === at ? 'now' : 'todo')),
    );
    expect(stepItem(DO_STEPS[at])).toHaveAttribute('aria-current', 'step');
    expect(screen.getByRole('button', { name: 'Destroy server' })).toBeVisible();
    expect(screen.getByText(/You can leave this page\. The server keeps setting up/)).toBeVisible();
  });

  it('names the account it was created with in the header, also when the page opens again', async () => {
    await resume('server-installing');
    const panel = await screen.findByRole('region', { name: 'Creating wrapt-home' });
    expect(
      within(panel).getByText('Company account: Northwind (ops@northwind.example)'),
    ).toBeVisible();
  });

  it.each(['server-creating', 'server-installing', 'server-dns', 'server-tls', 'server-answering'])(
    '%s: every step keeps its line, done or still to come, as in the mockup',
    async (scenario) => {
      await resume(scenario);
      await screen.findByRole('heading', { name: 'Creating wrapt-home' });
      expect(doLines()).toEqual(DO_LINES);
    },
  );

  it('server-ready: every step is done and keeps its line', async () => {
    await resume('server-ready');
    await screen.findByRole('heading', { name: 'wrapt-home is ready' });
    expect(DO_STEPS.map((name) => stepItem(name)?.getAttribute('data-status'))).toEqual([
      'done',
      'done',
      'done',
      'done',
      'done',
    ]);
    expect(doLines()).toEqual([
      ...DO_LINES.slice(0, 4),
      `The server is new and empty, and answers at https://${DOMAIN}.`,
    ]);
  });

  it.each([
    ['server-failed-size', ['DigitalOcean did not create it.', 'A few minutes.', null, null, null]],
    [
      'server-failed-fresh',
      ['Done', 'Done', 'Points there', 'Done', 'The server answered, but it is not new.'],
    ],
    ['server-gone', ['Done', 'The server is gone.', null, null, null]],
  ] as const)(
    '%s: a finished step says Done and a step not reached says no more, as in the mockup',
    async (scenario, lines) => {
      await resume(scenario);
      await screen.findByRole('heading', { name: 'Creating wrapt-home' });
      expect(doLines()).toEqual(lines);
    },
  );

  it('names both names and the address to point them at, and says they do not point there yet', async () => {
    const user = await doForm('server-dns');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    await screen.findByRole('heading', { name: 'Creating wrapt-home' });
    expect(
      await screen.findByRole('heading', {
        level: 4,
        name: new RegExp(
          `^Point ${DOMAIN.replaceAll('.', '\\.')} and files\\.${DOMAIN.replaceAll('.', '\\.')} to 203\\.0\\.113\\.10`,
        ),
      }),
    ).toBeVisible();
    expect(
      await screen.findByText(
        new RegExp(
          `^Not pointing there yet: ${DOMAIN.replaceAll('.', '\\.')} points to 198\\.51\\.100\\.7`,
        ),
      ),
    ).toBeVisible();
  });

  it('says Points there once the names do, while the certificate is awaited', async () => {
    const user = await doForm('server-tls');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByText('Points there')).toBeVisible();
    expect(step(/^Getting a certificate/)).toBeVisible();
  });

  it('ready: says it is new and empty and goes on to the move with Review the move', async () => {
    const user = await doForm('server-ready');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByRole('heading', { name: 'wrapt-home is ready' })).toBeVisible();
    expect(
      screen.getByText(`The server is new and empty, and answers at https://${DOMAIN}.`),
    ).toBeVisible();
    const before = requests.filter((r) => r.method === 'GET' && r.url === BASE).length;
    await user.click(screen.getByRole('button', { name: 'Review the move' }));
    await waitFor(() => {
      expect(requests.filter((r) => r.method === 'GET' && r.url === BASE).length).toBeGreaterThan(
        before,
      );
    });
    expect(localStorage.getItem('wrapt.move.server')).toBeNull();
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
  });

  it('reads the server again every few seconds and moves on', async () => {
    // The mock moves one step per read; the clock is the test's, so no real seconds pass.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const user = await doForm('connect');
      await user.click(screen.getByRole('button', { name: 'Create server' }));
      expect(await screen.findByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
      const creating = () => stepItem(/^Creating the server/);
      expect(creating()).toHaveAttribute('aria-current', 'step');
      // Every step keeps its line, so the step's status says where the server is. One interval
      // is one more read; stop once Creating the server is done, however many reads that takes.
      const done = () => creating()?.getAttribute('data-status') === 'done';
      for (let polls = 0; polls < 4 && !done(); polls += 1) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(MOVE_SERVER_POLL_MS);
        });
      }
      expect(creating()).toHaveAttribute('data-status', 'done');
      expect(stepItem(/^Installing Wrapt/)).not.toHaveAttribute('data-status', 'todo');
    } finally {
      vi.useRealTimers();
    }
  });

  it('size not offered: says so in the words of the mockup, with nothing to destroy', async () => {
    const user = await doForm('server-failed-size');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(
      await screen.findByText('DigitalOcean does not offer this size in this region.'),
    ).toBeVisible();
    expect(screen.getByText('Choose another size or region. Nothing was created.')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
    expect(step(/^Creating the server/).closest('li')).toHaveAttribute('data-status', 'bad');
  });

  it('not fresh: says the server already has a Wrapt, and can be destroyed', async () => {
    const user = await doForm('server-failed-fresh');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(
      await screen.findByText('This server already has a Wrapt with data or an administrator.'),
    ).toBeVisible();
    expect(screen.getByText('Moving needs a new, empty one.')).toBeVisible();
    // On one line, as in the mockup (the size note breaks its line; this one does not).
    expect(
      screen.getByText('This server already has a Wrapt with data or an administrator.')
        .parentElement,
    ).toHaveTextContent(
      'This server already has a Wrapt with data or an administrator. Moving needs a new, empty one.',
    );
    expect(screen.getByRole('button', { name: 'Destroy server' })).toBeVisible();
    expect(step(/^Ready to receive/).closest('li')).toHaveAttribute('data-status', 'bad');
  });

  it('deleted outside Wrapt: says nothing is left to destroy', async () => {
    const user = await doForm('server-gone');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    expect(await screen.findByText(/This server was deleted outside Wrapt/)).toBeVisible();
    expect(screen.getByText(/Nothing is left to destroy\. Create another one\./)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('Destroy server asks first, then destroys and goes back to the form', async () => {
    const user = await doForm('server-failed-fresh');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    await user.click(await screen.findByRole('button', { name: 'Destroy server' }));
    const dialog = await screen.findByRole('dialog', { name: 'Destroy wrapt-home?' });
    expect(within(dialog).getByText(/The droplet and everything on it is deleted/)).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Keep it' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writeUrls()).toEqual([`${BASE}/servers`]);
    await user.click(screen.getByRole('button', { name: 'Destroy server' }));
    await user.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Destroy wrapt-home' }),
    );
    expect(await screen.findByRole('heading', { name: 'DigitalOcean' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/servers`, `${BASE}/servers/${SERVER_ID}:destroy`]);
    expect(localStorage.getItem('wrapt.move.server')).toBeNull();
  });

  it('comes back to the progress when the page opens again', async () => {
    await resume('server-installing');
    expect(await screen.findByRole('heading', { name: 'Creating wrapt-home' })).toBeVisible();
    expect(stepItem(/^Installing Wrapt/)).toHaveAttribute('aria-current', 'step');
  });

  it('forgets a server that is gone and shows the first step', async () => {
    localStorage.setItem('wrapt.move.server', '0198a1c4-0000-7000-8000-0000000000ee');
    await open('connect');
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(localStorage.getItem('wrapt.move.server')).toBeNull();
  });
});

describe('AWS', () => {
  it('opens AWS with the link it gets, waits for the name to answer, and opens it again', async () => {
    const user = userEvent.setup();
    const opened = vi.spyOn(window, 'open').mockReturnValue(null);
    await open('server-dns');
    await choose(user, 'AWS');
    expect(await screen.findByLabelText('Region')).toHaveValue('eu-west-1');
    expect(screen.getByLabelText('Instance type')).toHaveValue('t3.xlarge');
    await user.type(screen.getByLabelText('Domain name'), DOMAIN);
    await user.click(screen.getByRole('button', { name: 'Open AWS' }));
    const link =
      'https://eu-west-1.console.aws.example/cloudformation/home#/stacks/quickCreateStack?stackName=wrapt-home';
    await waitFor(() => {
      expect(opened).toHaveBeenCalledWith(link, '_blank', 'noopener,noreferrer');
    });
    expect(lastBody()).toEqual({
      provider: 'aws',
      name: 'wrapt-home',
      region: 'eu-west-1',
      instance_type: 't3.xlarge',
      address: { kind: 'domain', host: DOMAIN },
    });
    expect(
      await screen.findByRole('heading', {
        level: 4,
        name: new RegExp(`^Waiting for https://${DOMAIN.replaceAll('.', '\\.')} to answer`),
      }),
    ).toBeVisible();
    expect(screen.getByText(/stack’s Outputs/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Open AWS again' }));
    expect(opened).toHaveBeenCalledTimes(2);
    expect(opened).toHaveBeenLastCalledWith(link, '_blank', 'noopener,noreferrer');
  });
});

describe('Start over (a server Wrapt did not create)', () => {
  /** AWS, with the name typed and the form sent: the waiting step. */
  async function waitingAws(user: User) {
    vi.spyOn(window, 'open').mockReturnValue(null);
    await open('server-dns');
    await choose(user, 'AWS');
    await user.type(await screen.findByLabelText('Domain name'), DOMAIN);
    await user.click(screen.getByRole('button', { name: 'Open AWS' }));
    await screen.findByRole('heading', {
      level: 4,
      name: new RegExp(`^Waiting for https://${DOMAIN.replaceAll('.', '\\.')} to answer`),
    });
  }

  it('asks first, then forgets the server and returns to the choices', async () => {
    const user = userEvent.setup();
    await waitingAws(user);
    expect(localStorage.getItem('wrapt.move.server')).toBe(SERVER_ID);
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    expect(await screen.findByText(/Wrapt stops waiting for it\./)).toBeVisible();
    expect(screen.getByText(/Delete the stack or the server yourself\./)).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/servers`]);
    await user.click(screen.getByRole('button', { name: 'Forget this server' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/servers`, `${BASE}/servers/${SERVER_ID}:release`]);
    expect(localStorage.getItem('wrapt.move.server')).toBeNull();
  });

  it('Keep waiting leaves everything as it is', async () => {
    const user = userEvent.setup();
    await waitingAws(user);
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    await user.click(await screen.findByRole('button', { name: 'Keep waiting' }));
    expect(writeUrls()).toEqual([`${BASE}/servers`]);
    expect(screen.queryByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeNull();
  });

  it('is offered on a failed server too', async () => {
    const user = userEvent.setup();
    server.use(
      http.get(`${BASE}/servers/:id`, () =>
        HttpResponse.json({
          id: SERVER_ID,
          name: 'wrapt-home',
          provider: 'aws',
          state: 'failed',
          address: `https://${DOMAIN}`,
          files_address: `https://files.${DOMAIN}`,
          address_kind: 'domain',
          created_at: '2026-10-20T09:50:00Z',
          updated_at: '2026-10-20T09:55:00Z',
          error: 'The server could not be reached.',
        }),
      ),
    );
    await waitingAws(user);
    expect(await screen.findByText('The server could not be reached.')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    await user.click(await screen.findByRole('button', { name: 'Forget this server' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(writeUrls().at(-1)).toBe(`${BASE}/servers/${SERVER_ID}:release`);
  });

  it('is not offered for a DigitalOcean server, which has Destroy server', async () => {
    const user = await doForm('server-dns');
    await user.click(screen.getByRole('button', { name: 'Create server' }));
    await screen.findByRole('heading', { name: 'Creating wrapt-home' });
    expect(screen.queryByRole('button', { name: 'Start over' })).toBeNull();
  });
});

describe('Kubernetes', () => {
  it('shows the Helm line with Copy and the setup file, then waits for the name', async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await open('server-dns');
    await choose(user, 'Kubernetes');
    await user.type(await screen.findByLabelText('Domain name'), DOMAIN);
    await user.click(screen.getByRole('button', { name: 'Create the Helm command' }));
    const helm = await screen.findByLabelText('Helm');
    expect(helm).toHaveTextContent('helm install wrapt');
    expect(helm).toHaveTextContent(`--set address=https://${DOMAIN}`);
    expect(lastBody()).toEqual({
      provider: 'kubernetes',
      name: 'wrapt-northwind-example',
      address: { kind: 'domain', host: DOMAIN },
      database: 'cluster',
    });
    await user.click(screen.getByRole('button', { name: 'Copy the helm' }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith(helm.textContent);
    });
    await user.click(screen.getByRole('button', { name: 'Download the setup file' }));
    await waitFor(() => {
      expect(downloadBlob).toHaveBeenCalledWith(expect.any(Blob), 'setup-token.sha256');
    });
    expect(screen.getByText(/Run it in the folder with the setup file/)).toBeVisible();
    expect(screen.getByText(/holds a one-time code/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'I have run it' }));
    expect(
      await screen.findByRole('heading', {
        level: 4,
        name: new RegExp(`^Waiting for https://${DOMAIN.replaceAll('.', '\\.')} to answer`),
      }),
    ).toBeVisible();
    expect(screen.getByText(/ingress address/)).toBeVisible();
  });

  it('sends database external for My own PostgreSQL and names the secret', async () => {
    const user = userEvent.setup();
    await open('server-dns');
    await choose(user, 'Kubernetes');
    await user.type(await screen.findByLabelText('Domain name'), DOMAIN);
    await user.selectOptions(screen.getByLabelText('Database'), 'external');
    // The chart reads the two keys of the secret: both are named before and after.
    expect(screen.getByText('url')).toBeVisible();
    expect(screen.getByText('migrator-url')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Create the Helm command' }));
    await screen.findByLabelText('Helm');
    expect(lastBody()).toMatchObject({ database: 'external' });
    expect(screen.getByText('wrapt-database')).toBeVisible();
    expect(screen.getByText('migrator-url')).toBeVisible();
    expect(screen.getByLabelText('Helm')).toHaveTextContent(
      '--set database.existingSecret=wrapt-database',
    );
  });
});

describe('Your own server', () => {
  it('shows the command with Copy, then waits for the name', async () => {
    const user = userEvent.setup();
    await open('server-dns');
    await choose(user, 'Your own server');
    await user.type(await screen.findByLabelText('Domain name'), DOMAIN);
    await user.click(screen.getByRole('button', { name: 'Create the command' }));
    const command = await screen.findByLabelText('Command');
    expect(command).toHaveTextContent(`--url https://${DOMAIN}`);
    expect(command).not.toHaveTextContent('--home-network');
    expect(screen.getByText(/Run this once on the server/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'I have run it' }));
    expect(await screen.findByText(/at the server’s address\./)).toBeVisible();
  });

  it('offers Home network only, with its warning and the name, and sends that address', async () => {
    const user = userEvent.setup();
    await open('server-dns');
    await choose(user, 'Your own server');
    const home = await screen.findByRole('radio', { name: 'Home network only' });
    expect(home).toBeEnabled();
    await user.click(home);
    expect(screen.getByText(/Enough for one person on this network, not for a team/)).toBeVisible();
    expect(screen.getByText('https://wrapt-box.local')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Create the command' }));
    const command = await screen.findByLabelText('Command');
    expect(command).toHaveTextContent('--home-network');
    expect(lastBody()).toMatchObject({
      provider: 'own',
      address: { kind: 'home_network', host: 'wrapt-box.local' },
    });
    await user.click(screen.getByRole('button', { name: 'I have run it' }));
    expect(
      await screen.findByText(
        'The server answers on your home network. This computer must be on that network.',
      ),
    ).toBeVisible();
    expect(
      screen.getByRole('heading', {
        level: 4,
        name: /^Waiting for https:\/\/wrapt-box\.local to answer/,
      }),
    ).toBeVisible();
  });

  // ADR-0125 R1: a server on the home network is connected only with the fingerprint it printed.
  const toHomeServer = async (user: ReturnType<typeof userEvent.setup>) => {
    await open('server-answering');
    await choose(user, 'Your own server');
    await user.click(await screen.findByRole('radio', { name: 'Home network only' }));
    await user.click(screen.getByRole('button', { name: 'Create the command' }));
    await screen.findByLabelText('Command');
    expect(
      screen.getByText(
        'Run this once on the server. It installs Docker and Wrapt, prints a fingerprint, and waits for this computer.',
      ),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'I have run it' }));
    return screen.findByLabelText('Fingerprint');
  };

  it('asks for the fingerprint once the server answers, and connects with it', async () => {
    const user = userEvent.setup();
    const field = await toHomeServer(user);
    expect(
      screen.getByRole('heading', { level: 4, name: /^https:\/\/wrapt-box\.local answered/ }),
    ).toBeVisible();
    expect(
      screen.getByRole('heading', {
        level: 4,
        name: /^Type the fingerprint the new server printed/,
      }),
    ).toBeVisible();
    expect(screen.getByText(/wrapt server status/)).toBeVisible();
    const connect = screen.getByRole('button', { name: 'Connect' });
    expect(connect).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Review the move' })).toBeNull();
    await user.type(field, 'k7qf 2m9x hd4p');
    await user.click(connect);
    expect(await screen.findByRole('button', { name: 'Review the move' })).toBeVisible();
    expect(writes().at(-1)?.url).toBe(`${BASE}/servers/${SERVER_ID}:connect`);
    expect(lastBody()).toEqual({ fingerprint: 'k7qf 2m9x hd4p' });
    expect(await screen.findByText('K7QF-2M9X-HD4P')).toBeVisible();
    expect(screen.queryByLabelText('Fingerprint')).toBeNull();
  });

  it('says under the field when the fingerprint does not match, and lets the admin try again', async () => {
    const user = userEvent.setup();
    const field = await toHomeServer(user);
    await user.type(field, 'K7QF-2M9X-HD40');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(
      await screen.findByText(
        'The server that answered at this address does not have that fingerprint.',
      ),
    ).toBeVisible();
    expect(
      screen.getByText(
        /^Nothing was sent\. .*another machine is answering at this address: stop and check your network\.$/,
      ),
    ).toBeVisible();
    expect(
      screen.getByRole('heading', {
        level: 4,
        name: 'Type the fingerprint the new server printed, failed',
      }),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Review the move' })).toBeNull();
    await user.clear(field);
    await user.type(field, '1234');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByText(/That is not a fingerprint\./)).toBeVisible();
    await user.clear(field);
    await user.type(field, 'K7QF-2M9X-HD4P');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('button', { name: 'Review the move' })).toBeVisible();
    expect(screen.queryByText(/does not have that fingerprint/)).toBeNull();
  });

  it('asks for no fingerprint for a server with its own domain', async () => {
    const user = userEvent.setup();
    await open('server-answering');
    await choose(user, 'Your own server');
    await user.type(await screen.findByLabelText('Domain name'), DOMAIN);
    await user.click(screen.getByRole('button', { name: 'Create the command' }));
    await screen.findByLabelText('Command');
    expect(screen.queryByText(/prints a fingerprint/)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'I have run it' }));
    await screen.findByRole('heading', { level: 4, name: /^Waiting for https:\/\/wrapt\./ });
    expect(screen.queryByLabelText('Fingerprint')).toBeNull();
  });
});

describe('The checks', () => {
  it('shows the runners card when the new server does not accept runner connections', async () => {
    await open('checks-runners');
    expect(await screen.findByRole('heading', { name: 'Runners' })).toBeVisible();
    expect(screen.getByText('Runners cannot follow:')).toBeVisible();
    expect(
      screen.getByText(/the new server does not accept runner connections yet\./),
    ).toBeVisible();
    expect(screen.getByText('build-box-1')).toBeVisible();
    expect(screen.getByText('The runner dials in')).toBeVisible();
    expect(screen.getByText('mac-mini-studio')).toBeVisible();
  });

  it('shows the two information panels of a move to a computer', async () => {
    await open('checks-computer');
    expect(
      await screen.findByRole('heading', { name: 'Stops working on a computer' }),
    ).toBeVisible();
    // The rail names the modules too: look inside the panel.
    const stops = screen.getByRole('region', { name: 'Stops working on a computer' });
    for (const name of ['Revenue', 'Web Analytics', 'A/B Tests', 'GitHub']) {
      expect(within(stops).getByText(name)).toBeVisible();
    }
    expect(screen.getByText(/They work again if Wrapt moves back to a server/)).toBeVisible();
    expect(screen.getByRole('heading', { name: 'Runners that cannot follow' })).toBeVisible();
    expect(screen.getByText('build-box-1')).toBeVisible();
    expect(screen.getByText(/Pair it again after the move; a relay comes later\./)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move now' })).toBeVisible();
  });

  it('shows neither card for an ordinary move', async () => {
    await open('checks-clear');
    await screen.findByRole('button', { name: 'Move now' });
    expect(screen.queryByRole('heading', { name: 'Runners' })).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Stops working on a computer' })).toBeNull();
  });
});

describe('To a computer (the way back)', () => {
  it('shows the three instructions and waits for the computer after the code is pasted', async () => {
    const user = userEvent.setup();
    await open('where-server');
    await choose(user, 'To a computer');
    expect(
      await screen.findByRole('heading', { name: 'Move this Wrapt to a computer' }),
    ).toBeVisible();
    const instructions = screen.getByText(/Type this server’s address there/).closest('ol');
    expect(within(instructions as HTMLElement).getAllByRole('listitem')).toHaveLength(3);
    expect(screen.getByText(/Bring Wrapt back from a server/)).toBeVisible();
    const wait = screen.getByRole('button', { name: 'Wait for the computer' });
    expect(wait).toBeDisabled();
    await user.type(screen.getByLabelText('Code from the computer'), 'wsetup_abc');
    await user.click(wait);
    expect(
      await screen.findByRole('heading', {
        level: 4,
        name: /^Waiting for the computer to connect…/,
      }),
    ).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/target:await`]);
    expect(lastBody()).toEqual({ code: 'wsetup_abc' });
    expect(screen.getByText(/Up to 15 minutes/)).toBeVisible();
    expect(screen.queryByRole('radiogroup')).toBeNull();
  });

  it('shows the wait when the page opens during it, and keeps reading the move', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      await open('await-waiting');
      expect(
        await screen.findByRole('heading', {
          level: 4,
          name: /^Waiting for the computer to connect…/,
        }),
      ).toBeVisible();
      const reads = () => requests.filter((r) => r.method === 'GET' && r.url === BASE).length;
      const first = reads();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4_000);
      });
      await waitFor(() => {
        expect(reads()).toBeGreaterThan(first);
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it('says when the 15 minutes ran out, and Try again asks for a new code', async () => {
    const user = userEvent.setup();
    await open('await-expired');
    expect(
      await screen.findByText('The 15 minutes ran out before the computer connected. Start again.'),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    await user.type(await screen.findByLabelText('Code from the computer'), 'wsetup_def');
    await user.click(screen.getByRole('button', { name: 'Wait for the computer' }));
    expect(
      await screen.findByRole('heading', {
        level: 4,
        name: /^Waiting for the computer to connect…/,
      }),
    ).toBeVisible();
    expect(lastBody()).toEqual({ code: 'wsetup_def' });
  });
});

describe('Arrived: after a move, on the new server', () => {
  const item = async (name: string) => {
    const row = (await screen.findByText(name)).closest('div.border-b');
    expect(row).not.toBeNull();
    return row as HTMLElement;
  };

  it('says where Wrapt came from and lists what still holds the old address', async () => {
    await open('arrived');
    expect(
      await screen.findByText(/^Moved here from https:\/\/laptop\.example:8080 on /),
    ).toBeVisible();
    expect(screen.getByText('Running here')).toBeVisible();
    expect(screen.getByRole('heading', { name: 'Reconnect' })).toBeVisible();
    expect(screen.getByText('5 still need a fix')).toBeVisible();
    const google = await item('Google sign-in');
    expect(within(google).getByText('The Google Cloud OAuth client')).toBeVisible();
    expect(
      within(google).getByText(
        `https://laptop.example:8080/auth/callback → https://${DOMAIN}/auth/callback`,
      ),
    ).toBeVisible();
    expect(within(google).getByText('Needs a fix')).toBeVisible();
    expect(within(await item('Northwind SSO')).getByText('Fixed')).toBeVisible();
    expect(within(await item('Google Calendar push')).getByText('Automatic')).toBeVisible();
    expect(within(await item('DigitalOcean OAuth app')).getByText('Not set up here')).toBeVisible();
    const github = await item('GitHub App webhook');
    expect(within(github).getByText('/v1/github/whk_…')).toBeVisible();
    expect(
      within(await item('Stripe webhook')).getByText(/the signing secret did not match/),
    ).toBeVisible();
    // The first step is still there, so another move can be started.
    expect(screen.getByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
  });

  it('Fix opens the steps; Test starts the provider check and goes there in the same tab', async () => {
    const user = userEvent.setup();
    const location = createFakeLocation('/settings/move');
    setAppLocation(location);
    await open('arrived');
    await user.click(await screen.findByRole('button', { name: 'Fix Google sign-in' }));
    expect(
      screen.getByText(
        `Add https://${DOMAIN}/auth/callback as an authorised redirect address for Google sign-in, then test it here.`,
      ),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Test' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([
        { kind: 'assign', url: 'https://accounts.example/o/oauth2/auth?state=mock-google' },
      ]);
    });
    expect(writeUrls()).toHaveLength(1);
    expect(writeUrls()[0]).toMatch(/\/reconnect\/sign_in(%3A|:)google:test$/);
  });

  it('Mark fixed records it, and the row says Fixed', async () => {
    const user = userEvent.setup();
    await open('arrived');
    await user.click(
      await screen.findByRole('button', { name: 'Fix Google (Calendar, Meet, Gmail) OAuth app' }),
    );
    await user.click(screen.getByRole('button', { name: 'Mark fixed' }));
    await waitFor(() => {
      expect(screen.getByText('4 still need a fix')).toBeVisible();
    });
    expect(writeUrls()[0]).toMatch(/\/reconnect\/oauth(%3A|:)google:done$/);
    expect(
      within(await item('Google (Calendar, Meet, Gmail) OAuth app')).getByText('Fixed'),
    ).toBeVisible();
  });

  it('a webhook shows its path behind Copy path', async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await open('arrived');
    await user.click(await screen.findByRole('button', { name: 'Fix GitHub App webhook' }));
    expect(screen.getByText(/set the webhook address to your hooks address/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Copy path' }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith('/v1/github/whk_7d2c91e4a0');
    });
    await user.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('button', { name: 'Copy path' })).toBeNull();
  });

  it('a registration this server does not have yet gets the settings step in plain words', async () => {
    const user = userEvent.setup();
    await open('arrived');
    await user.click(await screen.findByRole('button', { name: 'Fix DigitalOcean OAuth app' }));
    expect(screen.getByText(/does not have these settings yet/)).toBeVisible();
    expect(screen.getByText(/restart Wrapt/)).toBeVisible();
  });

  it('lists the runners with how they stand', async () => {
    await open('arrived');
    expect(await screen.findByRole('heading', { name: 'Runners' })).toBeVisible();
    expect(screen.getByText('5 runners')).toBeVisible();
    expect(within(await item('build-box-1')).getByText('Connected')).toBeVisible();
    expect(within(await item('mac-mini-studio')).getByText('Waiting for it to dial')).toBeVisible();
    expect(within(await item('lab-pc')).getByText('This computer cannot reach it')).toBeVisible();
  });

  it('marks the runner of the machine Wrapt runs on as This machine · Connected', async () => {
    await open('arrived');
    const here = await item('studio-mini');
    expect(within(here).getByText('This machine · Connected')).toBeVisible();
    expect(
      within(here).getByText('Wrapt runs on this machine now. Its runner keeps working'),
    ).toBeVisible();
    expect(within(here).queryByText('Connected')).toBeNull();
    // The other runners keep their chips.
    expect(within(await item('build-box-1')).queryByText(/This machine/)).toBeNull();
  });

  it('shows nothing of it on a server that never received a move', async () => {
    await open('connect');
    await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' });
    expect(screen.queryByText(/^Moved here from/)).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Reconnect' })).toBeNull();
  });
});

/** A paired machine becomes Wrapt's home (OV4g2; mockup `mvsPairedPick`, `mvsPairedCheck`, `mvsInstalling`). */
describe('A paired machine', () => {
  const PAIRING = '0198a1c4-0000-7000-8000-000000000110';
  const NO_ADDRESS = '0198a1c4-0000-7000-8000-000000000120';
  const FINGERPRINT = 'SHA256:q3V9mXc2Lr0bYt7KfWn4Hs8EpZ1uJd6AaGi5Oo0TxkM';
  const DRAFT_KEY = 'wrapt.move.paired-draft';
  const PAIRED_STEPS = [
    /^Checking the machine/,
    /^Downloading Wrapt/,
    /^Starting Wrapt/,
    /^Opening port 443/,
    /^Waiting for https:\/\//,
    /^Ready to receive/,
  ] as const;
  const statuses = () => PAIRED_STEPS.map((name) => stepItem(name)?.getAttribute('data-status'));
  const installBody = {
    provider: 'paired',
    pairing: PAIRING,
    fingerprint: FINGERPRINT,
    address: { kind: 'domain', host: 'wrapt.example.com' },
  };
  const FILES_LABEL = 'Files name on your network';
  const HOME_ADDRESS = {
    kind: 'home_network',
    host: '192.0.2.10',
    files_host: 'files.studio-mini.lan',
  };
  /** A paired machine's server as the API gives it, for the tests that need one in a state. */
  const pairedServer = (state: string, extra: Record<string, unknown> = {}) => ({
    id: RESUME_SERVER,
    name: 'studio-mini',
    provider: 'paired',
    state,
    address: 'https://192.0.2.10',
    files_address: 'https://files.studio-mini.lan',
    address_kind: 'home_network',
    created_at: '2026-10-20T09:50:00Z',
    updated_at: '2026-10-20T09:55:00Z',
    pairing: PAIRING,
    install_step: 'opening_port',
    ...extra,
  });
  const conflict = (detail: string) =>
    HttpResponse.json(
      {
        type: 'https://wrapt.example/problems/conflict',
        title: 'conflict',
        status: 409,
        code: 'conflict',
        reason: 'move_server_state',
        detail,
      },
      { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
    );

  /** Where should Wrapt go? > A paired machine > Continue: the list of machines. */
  async function pickStep(scenario: string) {
    const user = userEvent.setup();
    await open(scenario);
    await choose(user, 'A paired machine');
    return user;
  }

  /** The list, studio-mini picked and Continue pressed: Check it. */
  async function checkStep(scenario = 'paired-pick', machine = 'studio-mini') {
    const user = await pickStep(scenario);
    await user.click(await screen.findByRole('radio', { name: machine }));
    await user.click(screen.getByRole('button', { name: 'Continue' }));
    await screen.findByRole('region', { name: 'Check it' });
    return user;
  }

  async function install(user: User) {
    await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
    await user.type(screen.getByLabelText('Domain name'), 'wrapt.example.com');
    await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
  }

  describe('Pick the machine', () => {
    it('lists the machines, says why the others cannot be home, and gates Continue on a pick', async () => {
      const user = await pickStep('paired-pick');
      const region = await screen.findByRole('region', { name: 'Pick the machine' });
      expect(within(region).getByText('A machine already paired as a runner')).toBeVisible();
      const names = within(region)
        .getAllByRole('radio')
        .map((r) => document.getElementById(r.getAttribute('aria-labelledby') ?? '')?.textContent);
      expect(names).toEqual([
        'studio-mini',
        'garage-nuc',
        'edge-arm',
        'mac-lima',
        'old-box',
        'busy-host',
        'aws-runner',
      ]);
      for (const [name, why] of [
        ['edge-arm', 'Update this runner to make it Wrapt’s home'],
        ['mac-lima', 'Only a Linux machine with Docker can be Wrapt’s home. Coming later.'],
        ['old-box', 'Its Docker uses the older image store'],
        ['busy-host', 'Something already uses port 443 on it'],
        ['aws-runner', 'A server created on AWS: coming later'],
      ] as const) {
        expect(within(region).getByRole('radio', { name })).toBeDisabled();
        expect(within(region).getByText(why)).toBeVisible();
      }
      expect(within(region).getByRole('radio', { name: 'studio-mini' })).toBeEnabled();
      expect(within(region).getByRole('radio', { name: 'garage-nuc' })).toBeEnabled();
      // The link of each machine, and an available one says what it runs.
      expect(within(region).getAllByText('Connected')).toHaveLength(6);
      expect(within(region).getByText('Not connected')).toBeVisible();
      expect(within(region).getAllByText(/· Linux · Docker/)).toHaveLength(2);
      expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
      await user.click(within(region).getByRole('radio', { name: 'old-box' }));
      expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
      await user.click(within(region).getByRole('radio', { name: 'studio-mini' }));
      expect(within(region).getByRole('radio', { name: 'studio-mini' })).toBeChecked();
      expect(screen.getByRole('button', { name: 'Continue' })).toBeEnabled();
    });

    it('says there is no paired machine yet, with a link to Admin > Runners', async () => {
      await pickStep('paired-none');
      expect(await screen.findByText(/No paired machine yet\. Pair one in/)).toBeVisible();
      expect(screen.getByRole('link', { name: 'Admin → Runners → Add a machine' })).toHaveAttribute(
        'href',
        '/admin/runners',
      );
      expect(screen.queryByRole('radio')).toBeNull();
      expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    });

    it('Back returns to Where should Wrapt go?', async () => {
      const user = await pickStep('paired-pick');
      await screen.findByRole('region', { name: 'Pick the machine' });
      await user.click(screen.getByRole('button', { name: 'Back' }));
      expect(
        await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' }),
      ).toBeVisible();
    });

    it('asks the server for the machines when the step opens, and nothing else of the flow', async () => {
      await pickStep('paired-pick');
      await screen.findByRole('region', { name: 'Pick the machine' });
      expect(requests.filter((r) => r.url === `${BASE}/paired-machines`)).toHaveLength(1);
      expect(writes()).toEqual([]);
    });
  });

  describe('Check it', () => {
    it('shows the fingerprint, the address and the root note; Install waits for the tick', async () => {
      const user = await checkStep();
      const region = screen.getByRole('region', { name: 'Check it' });
      expect(within(region).getByText('studio-mini')).toBeVisible();
      expect(within(region).getByText(/studio-mini\.lan\.example/)).toBeVisible();
      expect(
        within(region).getByText('Fingerprint recorded when this machine was paired'),
      ).toBeVisible();
      expect(within(region).getByText(FINGERPRINT)).toBeVisible();
      expect(
        within(region).getByText(
          'Wrapt installs itself on this machine as an administrator (root). Its runner keeps working.',
        ),
      ).toBeVisible();
      const radios = within(region).getByRole('radiogroup', { name: 'Address' });
      expect(within(radios).getByRole('radio', { name: 'Home network only' })).toBeEnabled();
      const install = within(region).getByRole('button', { name: 'Install Wrapt on studio-mini' });
      expect(install).toBeDisabled();
      await user.click(
        within(region).getByRole('checkbox', {
          name: 'This is the machine I mean: it shows this fingerprint',
        }),
      );
      expect(install).toBeEnabled();
    });

    it('says the machine answers at its address, without the port, when Wrapt dials it', async () => {
      const user = await checkStep();
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      expect(screen.getByText(/Enough for one person on this network/)).toBeVisible();
      expect(screen.getByText(/The machine answers at/)).toHaveTextContent(
        'The machine answers at https://192.0.2.10',
      );
      expect(screen.queryByLabelText('Name on your network')).toBeNull();
      await user.type(screen.getByLabelText(FILES_LABEL), 'files.studio-mini.lan');
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      await screen.findByRole('region', { name: 'Installing on studio-mini' });
      expect(lastBody()).toEqual({ ...installBody, address: HOME_ADDRESS });
    });

    it('asks for a second name when the machine is reached by an address, and sends nothing without it', async () => {
      const user = await checkStep();
      expect(screen.queryByLabelText(FILES_LABEL)).toBeNull();
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      expect(screen.getByLabelText(FILES_LABEL)).toHaveAttribute('placeholder', 'files.wrapt.lan');
      expect(
        screen.getByText(
          'Wrapt serves files at a second name. Point it at this machine on your network.',
        ),
      ).toBeVisible();
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      expect(
        await screen.findByText('Give a name for the files address too, such as files.wrapt.lan.'),
      ).toBeVisible();
      expect(writes()).toEqual([]);
    });

    it('wants the files name to be a name, not an address', async () => {
      const user = await checkStep();
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      await user.type(screen.getByLabelText(FILES_LABEL), '192.0.2.11');
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      expect(
        await screen.findByText('Give a name for the files address too, such as files.wrapt.lan.'),
      ).toBeVisible();
      expect(writes()).toEqual([]);
    });

    it('sends no files name when the machine is reached by a name', async () => {
      const user = await checkStep('paired-pick', 'garage-nuc');
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      await user.type(screen.getByLabelText('Name on your network'), 'garage-nuc.local');
      expect(screen.queryByLabelText(FILES_LABEL)).toBeNull();
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on garage-nuc' }));
      await screen.findByRole('region', { name: 'Installing on garage-nuc' });
      expect(lastBody().address).toEqual({ kind: 'home_network', host: 'garage-nuc.local' });
    });

    it('shows the words of a 409 that says the machine is still being removed', async () => {
      server.use(
        http.post(`${BASE}/servers`, () =>
          conflict('studio-mini is still removing what was installed. Try again in a minute.'),
        ),
      );
      const user = await checkStep();
      await install(user);
      expect(
        await screen.findByText(
          'studio-mini is still removing what was installed. Try again in a minute.',
        ),
      ).toBeVisible();
      expect(screen.getByRole('region', { name: 'Check it' })).toBeVisible();
    });

    it('asks for the name when Wrapt does not know the machine’s address', async () => {
      const user = await checkStep('paired-pick', 'garage-nuc');
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      await user.type(screen.getByLabelText('Name on your network'), 'garage-nuc.local');
      expect(screen.getByText(/The machine answers at/)).toHaveTextContent(
        'The machine answers at https://garage-nuc.local',
      );
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on garage-nuc' }));
      await screen.findByRole('region', { name: 'Installing on garage-nuc' });
      expect(lastBody()).toMatchObject({
        provider: 'paired',
        pairing: NO_ADDRESS,
        address: { kind: 'home_network', host: 'garage-nuc.local' },
      });
    });

    it('sends the machine, its fingerprint and the address, then shows the install', async () => {
      const user = await checkStep();
      await install(user);
      expect(
        await screen.findByRole('region', { name: 'Installing on studio-mini' }),
      ).toBeVisible();
      expect(writeUrls()).toEqual([`${BASE}/servers`]);
      expect(lastBody()).toEqual(installBody);
      expect(localStorage.getItem('wrapt.move.server')).toBe(SERVER_ID);
    });

    it('asks for a domain before it sends anything', async () => {
      const user = await checkStep();
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      expect(
        await screen.findByText('Type the domain name the server will answer at.'),
      ).toBeVisible();
      expect(writes()).toEqual([]);
    });

    it('Back returns to the list with the machine still picked', async () => {
      const user = await checkStep();
      await user.click(screen.getByRole('button', { name: 'Back' }));
      expect(await screen.findByRole('region', { name: 'Pick the machine' })).toBeVisible();
      expect(screen.getByRole('radio', { name: 'studio-mini' })).toBeChecked();
    });

    it('shows the words of a 409 move_paired_unavailable and stays on the card', async () => {
      server.use(
        http.post(`${BASE}/servers`, () =>
          HttpResponse.json(
            {
              type: 'https://wrapt.example/problems/conflict',
              title: 'conflict',
              status: 409,
              code: 'conflict',
              reason: 'move_paired_unavailable',
              machine_reason: 'ports_busy',
              detail: 'Something already uses port 443 on studio-mini.',
            },
            { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
          ),
        ),
      );
      const user = await checkStep();
      await install(user);
      expect(
        await screen.findByText('Something already uses port 443 on studio-mini.'),
      ).toBeVisible();
      expect(screen.getByRole('region', { name: 'Check it' })).toBeVisible();
    });

    it('sends the person back to the list when the machine or its fingerprint changed', async () => {
      server.use(
        http.post(`${BASE}/servers`, () =>
          HttpResponse.json(
            {
              type: 'https://wrapt.example/problems/conflict',
              title: 'conflict',
              status: 409,
              code: 'conflict',
              reason: 'move_paired_fingerprint',
            },
            { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
          ),
        ),
      );
      const user = await checkStep();
      await install(user);
      expect(await screen.findByRole('region', { name: 'Pick the machine' })).toBeVisible();
      expect(screen.getByText(/changed since it was paired/)).toBeVisible();
      expect(screen.getByRole('button', { name: 'Continue' })).toBeEnabled();
    });
  });

  describe('Sign in again, inside the card', () => {
    const PROMPT = 'Sign in again to continue.';

    it('asks inline on 403 step_up_required, not with the page prompt, and keeps the form', async () => {
      const user = await checkStep('paired-stepup');
      await install(user);
      const alert = await screen.findByRole('alert');
      expect(alert).toHaveTextContent(
        `${PROMPT} Installing Wrapt on a machine needs a recent sign-in.`,
      );
      expect(screen.queryByText("Confirm it's you")).toBeNull();
      expect(screen.queryByRole('link', { name: 'Sign in again' })).toBeNull();
      const card = screen.getByRole('region', { name: 'Check it' });
      expect(within(card).getByRole('link', { name: 'Continue' })).toHaveAttribute(
        'href',
        `/auth/login?step_up=1&return=${encodeURIComponent('/settings/move')}`,
      );
      expect(
        within(card).getByRole('button', { name: 'Install Wrapt on studio-mini' }),
      ).toBeDisabled();
      expect(screen.getByLabelText('Domain name')).toHaveValue('wrapt.example.com');
    });

    it('Not now hides the prompt and Install works again', async () => {
      const user = await checkStep('paired-stepup');
      await install(user);
      await screen.findByText(PROMPT);
      await user.click(screen.getByRole('button', { name: 'Not now' }));
      expect(screen.queryByText(PROMPT)).toBeNull();
      expect(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' })).toBeEnabled();
    });

    it('keeps the draft when the person goes to sign in', async () => {
      const user = await checkStep('paired-stepup');
      await install(user);
      const link = await screen.findByRole('link', { name: 'Continue' });
      // jsdom does not navigate; stop the click where the page would leave.
      link.addEventListener('click', (event) => {
        event.preventDefault();
      });
      await user.click(link);
      expect(JSON.parse(sessionStorage.getItem(DRAFT_KEY) ?? 'null')).toEqual({
        pairing: PAIRING,
        ticked: true,
        kind: 'domain',
        domain: 'wrapt.example.com',
        home: '192.0.2.10',
        filesHost: '',
        stepUp: false,
      });
    });

    it('keeps the files name in the draft when the person leaves to sign in again', async () => {
      const user = await checkStep('paired-stepup');
      await user.click(screen.getByRole('radio', { name: 'Home network only' }));
      await user.type(screen.getByLabelText(FILES_LABEL), 'files.studio-mini.lan');
      await user.click(screen.getByRole('checkbox', { name: /This is the machine I mean/ }));
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      const link = await screen.findByRole('link', { name: 'Continue' });
      link.addEventListener('click', (event) => {
        event.preventDefault();
      });
      await user.click(link);
      expect(JSON.parse(sessionStorage.getItem(DRAFT_KEY) ?? 'null')).toMatchObject({
        kind: 'home_network',
        home: '192.0.2.10',
        filesHost: 'files.studio-mini.lan',
      });
    });

    it('opens a draft saved with the files name at Check it with the field filled', async () => {
      sessionStorage.setItem(
        DRAFT_KEY,
        JSON.stringify({
          pairing: PAIRING,
          ticked: true,
          kind: 'home_network',
          domain: '',
          home: '192.0.2.10',
          filesHost: 'files.studio-mini.lan',
          stepUp: false,
        }),
      );
      await open('paired-pick');
      await screen.findByRole('region', { name: 'Check it' });
      expect(screen.getByLabelText(FILES_LABEL)).toHaveValue('files.studio-mini.lan');
    });

    it('comes back at Check it with everything filled, and installs only when pressed again', async () => {
      sessionStorage.setItem(
        DRAFT_KEY,
        JSON.stringify({
          pairing: PAIRING,
          ticked: true,
          kind: 'domain',
          domain: 'wrapt.example.com',
          home: '',
          stepUp: false,
        }),
      );
      await open('paired-pick');
      const card = await screen.findByRole('region', { name: 'Check it' });
      expect(within(card).getByText('studio-mini')).toBeVisible();
      expect(
        within(card).getByRole('checkbox', { name: /This is the machine I mean/ }),
      ).toBeChecked();
      expect(screen.getByLabelText('Domain name')).toHaveValue('wrapt.example.com');
      expect(writes()).toEqual([]);
      expect(sessionStorage.getItem(DRAFT_KEY)).toBeNull();
      const user = userEvent.setup();
      await user.click(screen.getByRole('button', { name: 'Install Wrapt on studio-mini' }));
      await screen.findByRole('region', { name: 'Installing on studio-mini' });
      expect(lastBody()).toEqual(installBody);
      expect(sessionStorage.getItem(DRAFT_KEY)).toBeNull();
    });

    it('ignores a draft that is not one', async () => {
      sessionStorage.setItem(DRAFT_KEY, '{"pairing": 3}');
      await open('paired-pick');
      expect(
        await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' }),
      ).toBeVisible();
    });
  });

  describe('Installing', () => {
    it('paired-installing: two steps done, one running, the rest to come', async () => {
      localStorage.setItem('wrapt.move.server', RESUME_SERVER);
      await open('paired-installing');
      const card = await screen.findByRole('region', { name: 'Installing on studio-mini' });
      expect(within(card).getByText('https://wrapt.example.com')).toBeVisible();
      expect(statuses()).toEqual(['done', 'done', 'now', 'todo', 'todo', 'todo']);
      expect(stepItem(PAIRED_STEPS[2])).toHaveAttribute('aria-current', 'step');
      expect(lineOf(PAIRED_STEPS[0])).toBe('Done');
      expect(lineOf(PAIRED_STEPS[1])).toBe('Done');
      expect(lineOf(PAIRED_STEPS[3])).toBe('Wrapt listens for browsers and runners.');
      expect(
        screen.getByRole('heading', {
          level: 4,
          name: /^Waiting for https:\/\/wrapt\.example\.com to answer/,
        }),
      ).toBeVisible();
      expect(
        screen.getByText(
          'You can leave this page. Wrapt keeps installing, and this step comes back when you return.',
        ),
      ).toBeVisible();
      expect(screen.getByRole('button', { name: 'Back' })).toBeVisible();
      expect(screen.queryByRole('button', { name: 'Review the move' })).toBeNull();
    });

    it('moves on as the machine reports each step', async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      try {
        const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime.bind(vi) });
        await open('paired-pick');
        await choose(user, 'A paired machine');
        await user.click(await screen.findByRole('radio', { name: 'studio-mini' }));
        await user.click(screen.getByRole('button', { name: 'Continue' }));
        await install(user);
        await screen.findByRole('region', { name: 'Installing on studio-mini' });
        expect(statuses()[0]).toBe('now');
        // One interval is one more read; stop once Checking the machine is done.
        for (let polls = 0; polls < 6 && statuses()[0] !== 'done'; polls += 1) {
          await act(async () => {
            await vi.advanceTimersByTimeAsync(MOVE_SERVER_POLL_MS);
          });
        }
        expect(statuses()[0]).toBe('done');
        expect(statuses()[1]).not.toBe('todo');
      } finally {
        vi.useRealTimers();
      }
    });

    it('paired-ready: every step is done and Review the move goes on to the move', async () => {
      localStorage.setItem('wrapt.move.server', RESUME_SERVER);
      const user = userEvent.setup();
      await open('paired-ready');
      await screen.findByRole('region', { name: 'Installing on studio-mini' });
      expect(statuses()).toEqual(['done', 'done', 'done', 'done', 'done', 'done']);
      expect(screen.queryByText(/You can leave this page/)).toBeNull();
      await user.click(screen.getByRole('button', { name: 'Review the move' }));
      expect(
        await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' }),
      ).toBeVisible();
      expect(localStorage.getItem('wrapt.move.server')).toBeNull();
    });

    it('comes back to the install when the page opens again', async () => {
      localStorage.setItem('wrapt.move.server', RESUME_SERVER);
      await open('paired-installing');
      expect(
        await screen.findByRole('region', { name: 'Installing on studio-mini' }),
      ).toBeVisible();
      expect(screen.queryByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeNull();
    });
  });

  describe('When the install failed', () => {
    async function failed() {
      localStorage.setItem('wrapt.move.server', RESUME_SERVER);
      const user = userEvent.setup();
      await open('paired-failed');
      await screen.findByRole('region', { name: 'Installing on studio-mini' });
      // Try again needs the machines, which the page asks for as it opens.
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Try again' })).toBeEnabled();
      });
      return user;
    }

    it('marks the step it reached and says in words that nothing changed', async () => {
      await failed();
      expect(statuses()).toEqual(['done', 'done', 'done', 'bad', 'todo', 'todo']);
      expect(
        within(stepItem(PAIRED_STEPS[3]) as HTMLElement).getByText(
          'Something already uses port 443 on this machine.',
        ),
      ).toBeVisible();
      expect(
        screen.getByText('Nothing changed here. Its runner is still paired and working.'),
      ).toBeVisible();
      expect(
        screen.getByText('Start over removes what was installed on the machine.'),
      ).toBeVisible();
      expect(screen.getByRole('button', { name: 'Start over' })).toHaveAttribute(
        'title',
        'Removes what was installed on the machine',
      );
      expect(screen.queryByText(/You can leave this page/)).toBeNull();
      expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
    });

    it('Try again sends the same create again', async () => {
      const user = await failed();
      await user.click(screen.getByRole('button', { name: 'Try again' }));
      await waitFor(() => {
        expect(writeUrls()).toEqual([`${BASE}/servers`]);
      });
      expect(lastBody()).toEqual(installBody);
    });

    it('Try again sends the files name too when the machine was reached by an address', async () => {
      server.use(
        http.get(`${BASE}/servers/:id`, () =>
          HttpResponse.json(pairedServer('failed', { error: 'Port 443 is busy.' })),
        ),
      );
      const user = await failed();
      await user.click(screen.getByRole('button', { name: 'Try again' }));
      await waitFor(() => {
        expect(writeUrls()).toEqual([`${BASE}/servers`]);
      });
      expect(lastBody()).toEqual({ ...installBody, address: HOME_ADDRESS });
    });

    it('Try again that needs a sign-in comes back to Check it with the prompt', async () => {
      server.use(
        http.post(`${BASE}/servers`, () =>
          HttpResponse.json(
            {
              type: 'https://wrapt.example/problems/step_up_required',
              title: 'step_up_required',
              status: 403,
              code: 'step_up_required',
            },
            { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
          ),
        ),
      );
      const user = await failed();
      await user.click(screen.getByRole('button', { name: 'Try again' }));
      const card = await screen.findByRole('region', { name: 'Check it' });
      expect(within(card).getByText('Sign in again to continue.')).toBeVisible();
      expect(within(card).getByRole('link', { name: 'Continue' })).toBeVisible();
      expect(screen.queryByText("Confirm it's you")).toBeNull();
      expect(screen.getByLabelText('Domain name')).toHaveValue('wrapt.example.com');
      expect(
        within(card).getByRole('checkbox', { name: /This is the machine I mean/ }),
      ).toBeChecked();
    });

    it('Start over removes what was installed, then goes back to Check it', async () => {
      const user = await failed();
      await user.click(screen.getByRole('button', { name: 'Start over' }));
      expect(await screen.findByRole('region', { name: 'Check it' })).toBeVisible();
      expect(writeUrls()).toEqual([`${BASE}/servers/${RESUME_SERVER}:release`]);
      expect(localStorage.getItem('wrapt.move.server')).toBeNull();
      expect(screen.getByLabelText('Domain name')).toHaveValue('wrapt.example.com');
    });

    it('Start over shows the machine’s words when it cannot be reached, and keeps the row', async () => {
      server.use(
        http.post(`${BASE}/servers/:id\\:release`, () =>
          HttpResponse.json(
            {
              type: 'https://wrapt.example/problems/conflict',
              title: 'conflict',
              status: 409,
              code: 'conflict',
              reason: 'move_server_state',
              detail:
                'studio-mini is not connected right now, so nothing could be removed from it.',
            },
            { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
          ),
        ),
      );
      const user = await failed();
      await user.click(screen.getByRole('button', { name: 'Start over' }));
      expect(
        await screen.findByText(
          'studio-mini is not connected right now, so nothing could be removed from it.',
        ),
      ).toBeVisible();
      expect(screen.getByRole('region', { name: 'Installing on studio-mini' })).toBeVisible();
      expect(localStorage.getItem('wrapt.move.server')).toBe(RESUME_SERVER);
    });
  });

  describe('Start over on an install that is still running', { timeout: 10_000 }, () => {
    /** The server reads: the first states in order, then the last one for every read after. */
    const reads = (...answers: Record<string, unknown>[]) => {
      let n = 0;
      server.use(
        http.get(`${BASE}/servers/:id`, () => {
          const answer = answers[Math.min(n, answers.length - 1)];
          n += 1;
          return HttpResponse.json(answer);
        }),
      );
    };
    const REMOVING = 'Removing what was installed on the machine. This takes a minute.';

    async function running(scenario = 'paired-installing') {
      localStorage.setItem('wrapt.move.server', RESUME_SERVER);
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime.bind(vi) });
      await open(scenario);
      await screen.findByRole('region', { name: 'Installing on studio-mini' });
      return user;
    }
    /** One interval is one more read; stop once `done` holds (at most four reads). */
    const readsUntil = async (done: () => boolean) => {
      for (let polls = 0; polls < 4 && !done(); polls += 1) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(MOVE_SERVER_POLL_MS);
        });
      }
    };
    /**
     * Start over, once the machines are loaded and the button can be pressed. The button waits
     * for the paired machines (`PairedForm` passes `machinesQuery.isPending` as `retrying`), which
     * took over the default second on a loaded CI runner, so this waits up to four.
     */
    const startOver = async (user: User) => {
      const button = screen.getByRole('button', { name: 'Start over' });
      await waitFor(
        () => {
          expect(button).toBeEnabled();
        },
        { timeout: 4000 },
      );
      await user.click(button);
    };

    beforeEach(() => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
    });
    afterEach(() => {
      vi.useRealTimers();
    });

    it('shows that it is being removed, with no buttons, then goes back to Check it', async () => {
      const user = await running();
      await startOver(user);
      expect(await screen.findByText(REMOVING)).toBeVisible();
      expect(writeUrls()).toEqual([`${BASE}/servers/${RESUME_SERVER}:release`]);
      expect(screen.queryByRole('button', { name: 'Start over' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull();
      expect(statuses()).toEqual(['done', 'done', 'now', 'todo', 'todo', 'todo']);
      expect(localStorage.getItem('wrapt.move.server')).toBe(RESUME_SERVER);
      await readsUntil(() => screen.queryByRole('region', { name: 'Check it' }) !== null);
      expect(await screen.findByRole('region', { name: 'Check it' })).toBeVisible();
      expect(localStorage.getItem('wrapt.move.server')).toBeNull();
    });

    it('shows the machine’s words when the removal fails', async () => {
      const user = await running();
      reads(
        pairedServer('destroying'),
        pairedServer('failed', { error: 'studio-mini refused to remove it: port 443 is in use.' }),
      );
      await startOver(user);
      expect(await screen.findByText(REMOVING)).toBeVisible();
      await readsUntil(() => screen.queryByText(REMOVING) === null);
      expect(
        await screen.findByText('studio-mini refused to remove it: port 443 is in use.'),
      ).toBeVisible();
      expect(screen.queryByText(REMOVING)).toBeNull();
      expect(screen.getByRole('button', { name: 'Try again' })).toBeVisible();
    });

    it('opens again on the removal when the page returns during it', async () => {
      reads(pairedServer('destroying'));
      await running();
      expect(await screen.findByText(REMOVING)).toBeVisible();
      expect(screen.queryByRole('button', { name: 'Start over' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
    });

    it('still answers released at once for a failed install', async () => {
      const user = await running('paired-failed');
      await startOver(user);
      expect(await screen.findByRole('region', { name: 'Check it' })).toBeVisible();
      expect(screen.queryByText(REMOVING)).toBeNull();
    });
  });
});
