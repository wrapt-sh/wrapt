import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import type { AuthOptions } from '@/shell/onboarding/public/auth-api';
import {
  baseOptions,
  fakePublicApi,
  type FakeAnswer,
  type FakeRoutes,
} from '@/shell/onboarding/public/fixtures';
import { MOVE_IN_POLL_MS } from './BringBackCard';
import { groupedCode } from './move-in-api';
import { SetupEntryPage } from './SetupEntryPage';

/** "Bring Wrapt back from a server" on a new local Wrapt (OV4g, mockup `#bring-back`). */

const pending: Partial<AuthOptions> = {
  setup: 'pending',
  admin_exists: false,
  providers: [],
  local: true,
};
const OPTIONS = 'GET /auth/options';
const READ = 'GET /auth/setup/move-in';
const START = 'POST /auth/setup/move-in';
const STOP = 'POST /auth/setup/move-in:stop';
const SERVER = 'https://wrapt.northwind.example';
const CODE = 'wsetup_Q27HkRVn4xLpD38FwTZc6M';
/** The code as the card shows it (mockup `#bring-back`); Copy takes `CODE`. */
const GROUPED = 'wsetup_Q2 7HkR Vn4x LpD3 8FwT Zc6M';
const LOOPBACK = 'http://localhost:7300';

/** A dialer the test steers: `state` is what the next read answers. */
function dialer(first = 'none') {
  const dial = { state: first, error: null as string | null };
  const read = (): FakeAnswer => ({
    data: {
      state: dial.state,
      source: dial.state === 'none' ? null : SERVER,
      last_error: dial.error,
      started_at: null,
    },
  });
  return {
    dial,
    routes: {
      [READ]: read,
      [START]: () => {
        dial.state = 'dialing';
        return { data: { code: CODE } };
      },
      [STOP]: () => {
        dial.state = 'stopped';
        return read();
      },
    } satisfies FakeRoutes,
  };
}

function show({
  options = pending,
  routes = {},
  origin = LOOPBACK,
}: { options?: Partial<AuthOptions>; routes?: FakeRoutes; origin?: string } = {}) {
  const { api, calls } = fakePublicApi({
    [OPTIONS]: { data: { ...baseOptions, ...options } },
    ...routes,
  });
  const location = createFakeLocation(`${origin}/setup`);
  render(<SetupEntryPage api={api} location={location} replaceUrl={vi.fn()} />);
  return { calls, location };
}

const link = () => screen.queryByRole('button', { name: 'Bring Wrapt back from a server' });
const press = (name: string | RegExp) => userEvent.click(screen.getByRole('button', { name }));
const heading = (name: string) => screen.findByRole('heading', { level: 1, name });
const keys = (calls: { key: string }[]) => calls.map((c) => c.key);
/** Lets the poll fire once. */
const poll = () =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(MOVE_IN_POLL_MS + 50);
  });

async function openCard(routes: FakeRoutes) {
  const view = show({ routes });
  await heading('Welcome to Wrapt');
  await press('Bring Wrapt back from a server');
  await heading('Bring Wrapt back from a server');
  return view;
}

/** Types the server's address and sends it; the code card follows. */
async function sendAddress(address = SERVER) {
  await userEvent.type(screen.getByLabelText('Server address'), address);
  await press('Continue');
  await heading('Enter this code on the server');
}

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('Bring Wrapt back from a server: the link', () => {
  it('is on Start of the computer Wrapt runs on, and asks the server nothing until it is used', async () => {
    const { calls } = show();
    await heading('Welcome to Wrapt');
    expect(link()).toBeVisible();
    expect(keys(calls)).toEqual([OPTIONS]);
  });

  it('is not on another address, nor where the browser is not proven to be on this computer', async () => {
    show({ origin: 'https://wrapt.northwind.example' });
    await heading('Welcome to Wrapt');
    expect(link()).toBeNull();
  });

  it('is not offered when the server does not say this browser is local', async () => {
    show({ options: { ...pending, local: false } });
    await heading('Welcome to Wrapt');
    expect(link()).toBeNull();
  });
});

describe('Bring Wrapt back from a server: the address and the code', () => {
  it('asks for the address, then shows the code with Copy and I entered it', async () => {
    const { routes } = dialer();
    const { calls } = await openCard(routes);
    expect(screen.getByText(/Type the server’s address\./)).toBeVisible();
    expect(screen.getByText('Use this on a new Wrapt with nothing set up yet.')).toBeVisible();
    await sendAddress();
    expect(calls.find((c) => c.key === START)?.body).toEqual({ source: SERVER });
    expect(screen.getByText(GROUPED)).toBeVisible();
    expect(screen.getByText(/open Settings, Move Wrapt, To a computer and paste it/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Copy the code' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'I entered it' })).toBeVisible();
  });

  it('shows the code in groups of four, and Copy takes the code as it is', async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    const { routes } = dialer();
    await openCard(routes);
    await sendAddress();
    expect(screen.getByText(GROUPED)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Copy the code' }));
    expect(writeText).toHaveBeenCalledWith(CODE);
  });

  it('groups a setup code in fours from its end, the prefix with what is left', () => {
    expect(groupedCode(CODE)).toBe(GROUPED);
    expect(groupedCode(`wsetup_${'a'.repeat(43)}`)).toBe(
      ['wsetup_aaa', ...Array.from({ length: 10 }, () => 'aaaa')].join(' '),
    );
    expect(groupedCode('Q27HkRVn')).toBe('Q27H kRVn');
  });

  it('gives a bare server name https://', async () => {
    const { routes } = dialer();
    const { calls } = await openCard(routes);
    await sendAddress('wrapt.northwind.example');
    expect(calls.find((c) => c.key === START)?.body).toEqual({ source: SERVER });
  });

  it('asks for an address before it sends anything', async () => {
    const { routes } = dialer();
    const { calls } = await openCard(routes);
    await press('Continue');
    expect(screen.getByRole('alert')).toHaveTextContent(/^Type the server’s address/);
    expect(keys(calls)).not.toContain(START);
  });

  it('Back leaves the card for Start', async () => {
    const { routes } = dialer();
    await openCard(routes);
    await press('Back');
    expect(await heading('Welcome to Wrapt')).toBeVisible();
  });
});

describe('Bring Wrapt back from a server: the wait', () => {
  it('keeps the code above the steps while it waits, then goes through connected, receiving and ready', async () => {
    const { routes, dial } = dialer();
    await openCard(routes);
    await sendAddress();
    await press('I entered it');
    // As in the mockup: the title and the code stay, with the steps under them and Waiting for
    // the server the current one, until the server connects.
    expect(await heading('Enter this code on the server')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'I entered it' })).toBeNull();
    const code = screen.getByText(GROUPED);
    const waiting = screen.getByRole('heading', { level: 4, name: /^Waiting for the server/ });
    expect(code.compareDocumentPosition(waiting) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(waiting.closest('li')).toHaveAttribute('aria-current', 'step');
    expect(
      screen.getByText(
        'Type the code above on the server. This computer keeps asking it every few seconds.',
      ),
    ).toBeVisible();

    dial.state = 'connected';
    await poll();
    expect(await heading('Connected to the server')).toBeVisible();
    expect(screen.getByText('The server connected.')).toBeVisible();
    // The code worked: it is not shown again.
    expect(screen.queryByText(GROUPED)).toBeNull();

    dial.state = 'receiving';
    await poll();
    expect(await heading('Receiving Wrapt')).toBeVisible();
    expect(screen.getByText(/is sending its data here/)).toBeVisible();
    expect(screen.queryByText(GROUPED)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Copy the code' })).toBeNull();
    // Once the data arrives the process is fenced: there is nothing to stop from here.
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();

    dial.state = 'ready';
    await poll();
    expect(await heading('Ready to switch')).toBeVisible();
    expect(screen.getByText(/This computer has everything and checked every key/)).toBeVisible();
    expect(screen.queryByText(GROUPED)).toBeNull();
    expect(
      screen.getAllByRole('listitem').every((s) => s.getAttribute('data-status') === 'done'),
    ).toBe(true);
  });

  it('reloads when the move is committed, so this address serves the moved Wrapt', async () => {
    const { routes, dial } = dialer();
    const { location } = await openCard(routes);
    await sendAddress();
    await press('I entered it');
    dial.state = 'committed';
    await poll();
    expect(location.navigations.map((n) => n.kind)).toEqual(['reload']);
  });

  it('leaves the code step by itself when the server connects before I entered it is pressed', async () => {
    const { routes, dial } = dialer();
    await openCard(routes);
    await sendAddress();
    dial.state = 'receiving';
    await poll();
    expect(await heading('Receiving Wrapt')).toBeVisible();
    expect(screen.queryByText(GROUPED)).toBeNull();
  });

  it('after a reload while it waits for the server: Waiting for the server, without the code', async () => {
    // The code is shown once: a page opened again no longer has it.
    const { routes } = dialer('dialing');
    const { calls } = show({ routes });
    await heading('Welcome to Wrapt');
    await press('Bring Wrapt back from a server');
    expect(await heading('Waiting for the server')).toBeVisible();
    expect(
      screen.getByText(/It was shown once; to get a new one, stop and start again\./),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Copy the code' })).toBeNull();
    expect(keys(calls)).not.toContain(START);
  });

  it('comes back to the wait when the page opens during a move, with no code', async () => {
    const { routes } = dialer('receiving');
    const { calls } = show({ routes });
    await heading('Welcome to Wrapt');
    await press('Bring Wrapt back from a server');
    expect(await heading('Receiving Wrapt')).toBeVisible();
    expect(keys(calls)).not.toContain(START);
  });

  it('says in the server’s words why it cannot reach the address, and keeps trying', async () => {
    const { routes, dial } = dialer();
    await openCard(routes);
    await sendAddress();
    await press('I entered it');
    dial.error = `${SERVER} did not answer. This computer keeps trying.`;
    await poll();
    expect(
      await screen.findByText(`${SERVER} did not answer. This computer keeps trying.`),
    ).toBeVisible();
    expect(screen.getByRole('button', { name: 'Stop' })).toBeVisible();
  });

  it('returns to the address when the dialer stopped by itself', async () => {
    const { routes, dial } = dialer();
    await openCard(routes);
    await sendAddress();
    await press('I entered it');
    dial.state = 'stopped';
    await poll();
    expect(await heading('Bring Wrapt back from a server')).toBeVisible();
    expect(screen.getByRole('alert')).toHaveTextContent(
      'The connection to the server stopped. Start again.',
    );
  });
});

describe('Bring Wrapt back from a server: Stop', () => {
  it('stops the dialer and returns to the address step', async () => {
    const { routes } = dialer();
    const { calls } = await openCard(routes);
    await sendAddress();
    await press('I entered it');
    await press('Stop');
    expect(await heading('Bring Wrapt back from a server')).toBeVisible();
    expect(keys(calls)).toContain(STOP);
    expect(screen.getByLabelText('Server address')).toBeVisible();
    expect(screen.queryByText(GROUPED)).toBeNull();
  });

  it('can stop from the code step too', async () => {
    const { routes } = dialer();
    const { calls } = await openCard(routes);
    await sendAddress();
    await press('Stop');
    expect(await heading('Bring Wrapt back from a server')).toBeVisible();
    expect(keys(calls)).toContain(STOP);
  });
});

describe('Bring Wrapt back from a server: what is refused', () => {
  const refuse = (status: number, error: string): FakeAnswer => ({ status, body: { error } });

  it.each<[number, string, string]>([
    [
      409,
      'admin_exists',
      'This Wrapt already has an administrator, so it cannot receive another one. Use a new Wrapt with nothing set up.',
    ],
    [
      409,
      'dialer_active',
      'Another move to this computer is already running. Stop it first, then try again.',
    ],
    [422, 'invalid_source', 'Type the server’s address, such as https://wrapt.northwind.example.'],
    [
      403,
      'not_local',
      'Wrapt cannot confirm that you are on the computer it runs on. Open it on that computer to bring a Wrapt back.',
    ],
  ])('%s %s: says so in plain words and stays on the address', async (status, error, words) => {
    const { routes } = dialer();
    await openCard({ ...routes, [START]: () => refuse(status, error) });
    await userEvent.type(screen.getByLabelText('Server address'), SERVER);
    await press('Continue');
    await waitFor(() => {
      expect(screen.getByRole('alert')).toHaveTextContent(words);
    });
    expect(screen.getByLabelText('Server address')).toBeVisible();
  });

  it('says so when the computer cannot be asked at all', async () => {
    const { routes } = dialer();
    await openCard({ ...routes, [START]: () => refuse(503, 'unavailable') });
    await userEvent.type(screen.getByLabelText('Server address'), SERVER);
    await press('Continue');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Wrapt could not be reached on this computer. Check your connection.',
    );
  });

  it('says so when setup is already finished', async () => {
    show({ routes: { [READ]: refuse(404, 'not_found') } });
    await heading('Welcome to Wrapt');
    await press('Bring Wrapt back from a server');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Setup is already finished on this Wrapt, so nothing can be brought back to it.',
    );
  });
});
