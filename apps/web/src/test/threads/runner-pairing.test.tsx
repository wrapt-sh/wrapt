import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import {
  MOCK_LIMITED_CODE,
  MOCK_PAIRING_CODE,
  PAIRING_FINGERPRINTS,
  mockRunners,
  seedRunnerStates,
} from '@/mocks/runners';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Pairing a machine as a runner (OV4b, ADR-0125; mockup `MODALS.runnerpair`, `drawerRunner`):
 * Add a machine with its two ways in, the "Check the fingerprint" step, the pending, adopting and
 * confirmed states of the drawer, and the plain words of each refusal.
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
});

const URL = '/admin/threads.runners';
const PAIRINGS = '/api/v1/admin/runner-pairings';
/** The docker runners of the mock's cloud servers (OV4d): nothing replaces them, so they are offered. */
const CLOUD_DOCKER_RUNNERS = ['do-build-1', 'do-build-2', 'aws-ci-1', 'do-ann-1'];
const writes = (path?: string) =>
  mockRunners.writes.filter((w) => path === undefined || w.path === path);
const lastWrite = () => mockRunners.writes.at(-1);
const runner = (name: string) => {
  const found = mockRunners.runners.find((r) => r.name === name);
  if (!found) throw new Error(name);
  return found;
};
const rowOf = async (name: string) => {
  const row = await screen.findByRole('row', { name: `Open ${name}` });
  return within(row);
};
const openDrawer = async (name: string) => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole('row', { name: `Open ${name}` }));
  return { user, drawer: within(await screen.findByRole('dialog', { name })) };
};
const dialogOf = async (name: string) => within(await screen.findByRole('dialog', { name }));
// The first step of Add a machine picks where threads run; "A machine you control" is picked by
// default, and its two tabs are the next step.
const openAdd = async () => {
  await open(URL);
  const user = userEvent.setup();
  await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
  const choices = await dialogOf('Add a machine');
  await user.click(await choices.findByRole('button', { name: 'Continue' }));
  const dialog = await dialogOf('Add a machine');
  await dialog.findByRole('button', { name: 'It shows a code' });
  return { user, dialog };
};
type Dialog = Awaited<ReturnType<typeof openAdd>>['dialog'];
type User = ReturnType<typeof userEvent.setup>;
const fill = async (user: User, dialog: Dialog, address: string, code: string, name = '') => {
  await user.type(dialog.getByLabelText('Address'), address);
  await user.type(dialog.getByLabelText('Pairing code'), code);
  if (name) await user.type(dialog.getByLabelText('Name'), name);
};

// `fingerprintGroups` of the mockup's RNP_FP.a and .b.
const GROUPED_A = 'SHA256:q3Vt 9KxL m2Pa 7WdE 4nRb 8ZcY h1Uo Gf5s J0iT 6vNx 3Ak';
const GROUPED_B = 'SHA256:Hy7Z p0Qw Er4T n2Ls Ak9X b6Vc Md3J fUg8 oIe1 Ra5N t7Yu';

describe('the list', () => {
  it('has Add a machine as the one button, with no New runner', async () => {
    await open(URL);
    expect(await screen.findByRole('button', { name: 'Add a machine' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'New runner' })).toBeNull();
  });

  it('shows Waiting for confirmation for a new machine, and a new controller for a replacement', async () => {
    await open(URL);
    const attic = await rowOf('attic-server');
    expect(await attic.findByText('Waiting for confirmation')).toBeVisible();
    expect(attic.queryByText('Disabled')).toBeNull();
    const build = await rowOf('build-docker');
    expect(await build.findByText('New controller waiting')).toBeVisible();
    expect(build.getByText('Disabled')).toBeVisible();
    // A confirmed machine shows its state (OV4e): online with its slots.
    const studio = await rowOf('studio-mini');
    expect(studio.getByText('Online')).toBeVisible();
    expect(studio.getByText('0/2')).toBeVisible();
    expect(studio.queryByText('Waiting for confirmation')).toBeNull();
  });

  it('asks for the pairings only because a runner has one', async () => {
    mockRunners.pairings = [];
    let asked = 0;
    server.use(
      http.get(PAIRINGS, () => {
        asked += 1;
        return HttpResponse.json({ pairings: [] });
      }),
    );
    await open(URL);
    await rowOf('default');
    expect(asked).toBe(0);
  });
});

describe('the drawer', () => {
  it('shows a new machine as Pairing, with Enable held back', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('attic-server');
    expect(await drawer.findByRole('heading', { name: 'Pairing' })).toBeVisible();
    expect(drawer.getByText(GROUPED_B)).toBeVisible();
    expect(drawer.getAllByText('Waiting for confirmation').length).toBeGreaterThanOrEqual(2);
    expect(await drawer.findByText('192.168.1.52')).toBeVisible();
    expect(drawer.getByText(/Dec [12] by/)).toBeVisible();
    expect(await drawer.findByText('Tom Becker')).toBeVisible();
    expect(drawer.getByText('Confirm the machine’s fingerprint first.')).toBeVisible();
    const enable = drawer.getByRole('button', { name: 'Enable' });
    expect(enable).toHaveAttribute('aria-disabled', 'true');
    await user.click(enable);
    expect(await drawer.findByText('Confirm the fingerprint first')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('shows a replacement as New controller and leaves Enable alone', async () => {
    // The adopted runner was accepted before: only a pending new runner holds Enable back.
    const adopted = runner('build-docker');
    adopted.acknowledged_at = '2026-12-01T10:05:00.000Z';
    adopted.acknowledged_by = runner('studio-mini').acknowledged_by;
    await open(URL);
    const { drawer } = await openDrawer('build-docker');
    expect(await drawer.findByRole('heading', { name: 'New controller' })).toBeVisible();
    expect(drawer.getByText(/A new machine is replacing this runner’s controller\./)).toBeVisible();
    expect(drawer.getByText(GROUPED_A)).toBeVisible();
    expect(drawer.queryByText('Waiting for confirmation')).toBeNull();
    expect(drawer.getByRole('button', { name: 'Enable' })).not.toHaveAttribute('aria-disabled');
    expect(drawer.getByRole('button', { name: 'Confirm fingerprint' })).toBeVisible();
  });

  it('shows a confirmed machine with who confirmed it, by name', async () => {
    await open(URL);
    const { drawer } = await openDrawer('studio-mini');
    expect(await drawer.findByRole('heading', { name: 'Paired machine' })).toBeVisible();
    expect(
      drawer.getByText('SHA256:Bw2K d8Rt Mn5X qLc0 HzVe 7PsY a4Gj Fo9U iTr3 Nb6E k1Wp'),
    ).toBeVisible();
    // Maya also acknowledged the shared backend, so her name is on the page twice: ask the row.
    const confirmedBy = drawer.getByText('Confirmed by').parentElement;
    if (!confirmedBy) throw new Error('Confirmed by has no row');
    expect(await within(confirmedBy).findByText('Maya Lind')).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Cancel pairing' })).toBeNull();
  });

  it('has no pairing section for a runner nobody paired', async () => {
    await open(URL);
    const { drawer } = await openDrawer('k8s-prod');
    expect(drawer.getByRole('heading', { name: 'Capabilities' })).toBeVisible();
    for (const title of ['Pairing', 'New controller', 'Paired machine'])
      expect(drawer.queryByRole('heading', { name: title })).toBeNull();
  });

  it('confirms the fingerprint from the drawer and enables the runner', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('attic-server');
    await user.click(await drawer.findByRole('button', { name: 'Confirm fingerprint' }));
    const dialog = await dialogOf('Check the fingerprint');
    expect(dialog.getByText(GROUPED_B)).toBeVisible();
    expect(dialog.getByText('attic-server is paired but not enabled.')).toBeVisible();
    await user.click(await dialog.findByRole('checkbox', { name: /I understand the risk/ }));
    await user.click(dialog.getByRole('button', { name: 'Confirm and enable' }));
    expect(await screen.findByText('attic-server is paired')).toBeVisible();
    expect(writes().map((w) => [w.path, w.body])).toEqual([
      [
        `${PAIRINGS}/019a0000-0000-7000-8000-0000000000a1:confirm`,
        { fingerprint: PAIRING_FINGERPRINTS.b },
      ],
      ['/api/v1/admin/runners/attic-server:enable', { acknowledge: true }],
    ]);
    expect(runner('attic-server').enabled).toBe(true);
  });

  it('cancels a pairing from the drawer; the new runner goes with it', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('attic-server');
    await user.click(await drawer.findByRole('button', { name: 'Cancel pairing' }));
    expect(await screen.findByText('Pairing cancelled')).toBeVisible();
    expect(lastWrite()?.path).toBe(`${PAIRINGS}/019a0000-0000-7000-8000-0000000000a1:cancel`);
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: 'Open attic-server' })).toBeNull();
    });
  });

  it('keeps an adopted runner when its replacement is cancelled', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('build-docker');
    await user.click(await drawer.findByRole('button', { name: 'Cancel pairing' }));
    expect(await screen.findByText('Pairing cancelled')).toBeVisible();
    await waitFor(() => {
      expect(drawer.queryByRole('heading', { name: 'New controller' })).toBeNull();
    });
    expect(runner('build-docker')).toBeDefined();
  });

  it('asks for a recent sign-in to cancel', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, drawer } = await openDrawer('attic-server');
    await user.click(await drawer.findByRole('button', { name: 'Cancel pairing' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(runner('attic-server')).toBeDefined();
  });
});

describe('Add a machine: it shows a code', () => {
  it('has the address, the code, the name and the runner to replace', async () => {
    const { dialog } = await openAdd();
    expect(dialog.getByRole('button', { name: 'It shows a code' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(dialog.getByLabelText('Address')).toBeVisible();
    // A runner beside Wrapt: the server runs in a container, where 127.0.0.1 is not the machine.
    expect(dialog.getByText(/host\.docker\.internal/)).toBeVisible();
    expect(dialog.getByLabelText('Pairing code')).toBeVisible();
    expect(
      dialog.getByText('Taken from the machine’s hostname. Change it if you like.'),
    ).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Find machines on this network' })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Pair' })).toBeVisible();
  });

  it('offers Keep as a new runner, then the docker runners that nothing is replacing', async () => {
    const { dialog } = await openAdd();
    const select = dialog.getByLabelText('Replace an existing runner');
    await waitFor(() => {
      expect(within(select).getAllByRole('option').length).toBeGreaterThan(1);
    });
    expect(
      within(select)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual([
      'Keep as a new runner',
      'default',
      'lab-docker',
      'studio-mini',
      ...CLOUD_DOCKER_RUNNERS,
      'edge-arm',
      'garage-nuc',
    ]);
  });

  it('does not offer an unpaired runner to replace (OV4e)', async () => {
    seedRunnerStates();
    const { dialog } = await openAdd();
    const select = dialog.getByLabelText('Replace an existing runner');
    await waitFor(() => {
      expect(within(select).getAllByRole('option').length).toBeGreaterThan(4);
    });
    expect(
      within(select)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual([
      'Keep as a new runner',
      'default',
      'lab-docker',
      'studio-mini',
      ...CLOUD_DOCKER_RUNNERS,
      'edge-arm',
      'garage-nuc',
      'mac-mini',
      'build-box',
    ]);
  });

  it('shows the installer command the server builds', async () => {
    const { dialog } = await openAdd();
    expect(await dialog.findByText(/wrapt-install\.sh --runner --release 0\.1\.0/)).toBeVisible();
    expect(
      dialog.getByText(/--thread-image registry\.example\/wrapt\/thread@sha256:/),
    ).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Copy runner installer' })).toBeVisible();
    expect(dialog.queryByText(/runner_binary_url/)).toBeNull();
  });

  it('says what to set on the server when it cannot build the installer command', async () => {
    mockRunners.installerUnavailable = true;
    const { dialog } = await openAdd();
    expect(await dialog.findByText(/A release of Wrapt brings its own/)).toBeVisible();
    expect(dialog.getByText(/runner_binary_url/)).toBeVisible();
    expect(dialog.getByText(/runner_binary_sha256/)).toBeVisible();
    expect(dialog.getByText(/thread_image/)).toBeVisible();
    expect(dialog.queryByText(/wrapt-install\.sh --runner/)).toBeNull();
    expect(dialog.queryByRole('button', { name: 'Copy runner installer' })).toBeNull();
  });

  it('lists the machines found, and picking one fills the address and the name', async () => {
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Find machines on this network' }));
    const found = within(await dialog.findByRole('list', { name: 'Machines found' }));
    expect(found.getAllByRole('listitem')).toHaveLength(2);
    expect(found.getByText('build-box')).toBeVisible();
    expect(found.getByText('192.168.1.40')).toBeVisible();
    expect(found.getByText('SHA256:q3Vt9K…')).toBeVisible();
    expect(writes(`${PAIRINGS}:discover`)).toHaveLength(1);
    await user.click(found.getByRole('button', { name: /attic-server/ }));
    expect(dialog.getByLabelText('Address')).toHaveValue('192.168.1.52');
    expect(dialog.getByLabelText('Name')).toHaveValue('attic-server');
    expect(dialog.queryByRole('list', { name: 'Machines found' })).toBeNull();
  });

  it('keeps a name the person already typed when a machine is picked', async () => {
    const { user, dialog } = await openAdd();
    await user.type(dialog.getByLabelText('Name'), 'my-box');
    await user.click(dialog.getByRole('button', { name: 'Find machines on this network' }));
    await user.click(await dialog.findByRole('button', { name: /build-box/ }));
    expect(dialog.getByLabelText('Name')).toHaveValue('my-box');
    expect(dialog.getByLabelText('Address')).toHaveValue('192.168.1.40');
  });

  it('says so when no machine answers', async () => {
    server.use(http.post(`${PAIRINGS}:discover`, () => HttpResponse.json({ machines: [] })));
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Find machines on this network' }));
    expect(await dialog.findByText(/No machines answered/)).toBeVisible();
  });

  it('submits the address, the code and the runner to replace without the name, then shows the fingerprint', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE, 'build-lab');
    await waitFor(() => {
      expect(
        within(dialog.getByLabelText('Replace an existing runner')).getAllByRole('option').length,
      ).toBeGreaterThan(1);
    });
    await user.selectOptions(dialog.getByLabelText('Replace an existing runner'), 'lab-docker');
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe(PAIRINGS);
    });
    // The server refuses a name together with a runner to adopt: replacing sends only `adopt`.
    expect(lastWrite()?.body).toEqual({
      address: '192.168.1.40',
      code: MOCK_PAIRING_CODE,
      adopt: 'lab-docker',
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    const step2 = await dialogOf('Check the fingerprint');
    expect(step2.getByText(GROUPED_A)).toBeVisible();
    expect(step2.getByText('build-box is paired but not enabled.')).toBeVisible();
    expect(step2.getByText('192.168.1.40')).toBeVisible();
    expect(step2.getByText('Docker')).toBeVisible();
    expect(step2.getByText('sudo wrapt-sandbox runner status')).toBeVisible();
    expect(step2.getByRole('button', { name: 'Cancel pairing' })).toBeVisible();
    expect(step2.getByRole('button', { name: 'Confirm and enable' })).toBeVisible();
  });

  it('sends the name, and no adopt, for a new runner', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE, 'build-lab');
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe(PAIRINGS);
    });
    expect(lastWrite()?.body).toEqual({
      address: '192.168.1.40',
      code: MOCK_PAIRING_CODE,
      name: 'build-lab',
    });
  });

  it('sends only the address and the code when the rest is left empty', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE);
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    await waitFor(() => {
      expect(lastWrite()?.path).toBe(PAIRINGS);
    });
    expect(lastWrite()?.body).toEqual({ address: '192.168.1.40', code: MOCK_PAIRING_CODE });
  });

  it('asks for the address and the code, and sends nothing', async () => {
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    expect(
      await dialog.findByText('Enter the address and the code the machine shows.'),
    ).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('says a wrong code is wrong or expired, and creates nothing', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', 'AAAAA-BBBBB');
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    expect(
      await dialog.findByText(
        'That code is wrong or has expired. Check the code the machine shows now.',
      ),
    ).toBeVisible();
    expect(dialog.getByLabelText('Pairing code')).toHaveValue('AAAAA-BBBBB');
    expect(runner('lab-docker')).toBeDefined();
    expect(mockRunners.runners).toHaveLength(14);
  });

  it('tells a person who tried too often to wait', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_LIMITED_CODE);
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    expect(await dialog.findByText('Too many tries. Wait a minute and try again.')).toBeVisible();
  });

  it('says the machine could not be reached', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, 'down.example', MOCK_PAIRING_CODE);
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    expect(await dialog.findByText(/could not reach that machine/)).toBeVisible();
  });

  it('asks for a recent sign-in and keeps what was typed', async () => {
    mockState.stepUpRequired = true;
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE);
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
    expect(dialog.getByLabelText('Address')).toHaveValue('192.168.1.40');
    expect(dialog.getByLabelText('Pairing code')).toHaveValue(MOCK_PAIRING_CODE);
    expect(dialog.queryByRole('heading', { name: 'Check the fingerprint' })).toBeNull();
  });
});

describe('Add a machine: set it up with a command', () => {
  it('creates a token once and shows the cloud-init block and the installer command', async () => {
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Set it up with a command' }));
    expect(await dialog.findByText(/#cloud-config/)).toBeVisible();
    expect(
      dialog.getByText(/curl -fsSL https:\/\/wrapt\.example\/runner\/install\.sh -o/),
    ).toBeVisible();
    expect(
      dialog.getByText(/This one-time token works once and expires in 60 minutes/),
    ).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Copy cloud-init' })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Copy installer command' })).toBeVisible();
    expect(dialog.queryByRole('button', { name: 'Pair' })).toBeNull();
    expect(writes('/api/v1/admin/runner-pairing-tokens')).toHaveLength(1);
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    // Back and forth does not create a second token.
    await user.click(dialog.getByRole('button', { name: 'It shows a code' }));
    await user.click(dialog.getByRole('button', { name: 'Set it up with a command' }));
    expect(dialog.getByText(/#cloud-config/)).toBeVisible();
    expect(writes('/api/v1/admin/runner-pairing-tokens')).toHaveLength(1);
  });

  it('copies a block and says so', async () => {
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Set it up with a command' }));
    await dialog.findByText(/#cloud-config/);
    await user.click(dialog.getByRole('button', { name: 'Copy installer command' }));
    expect(await dialog.findByText('Copied.')).toBeVisible();
    expect(await navigator.clipboard.readText()).toMatch(/sudo bash wrapt-install\.sh/);
  });

  it('says what to set when the server has no address for runners', async () => {
    mockRunners.pairingUnavailable = true;
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Set it up with a command' }));
    expect(
      await dialog.findByText(/Pairing needs the address runners use to reach Wrapt\./),
    ).toBeVisible();
    expect(dialog.queryByText(/#cloud-config/)).toBeNull();
  });

  it('asks for a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    const { user, dialog } = await openAdd();
    await user.click(dialog.getByRole('button', { name: 'Set it up with a command' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
  });
});

describe('Check the fingerprint', () => {
  const pairNew = async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE, 'build-box');
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    return { user, step2: await dialogOf('Check the fingerprint') };
  };

  it('asks for the shared-backend acknowledgement before it confirms a new machine', async () => {
    const { user, step2 } = await pairNew();
    const before = writes().length;
    expect(await step2.findByRole('checkbox', { name: /I understand the risk/ })).not.toBeChecked();
    expect(step2.getByText('Shared daemon')).toBeVisible();
    // Wrapt cannot tell whether the machine is its own, so it always says what is at stake there.
    expect(
      step2.getByText(
        /If Wrapt itself runs on this machine, an agent that breaks out of its container also reaches Wrapt’s data and keys\./,
      ),
    ).toBeVisible();
    expect(step2.getByRole('button', { name: 'Confirm and enable' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await step2.findByText('Acknowledge the risk first.')).toBeVisible();
    expect(writes()).toHaveLength(before);
  });

  it('confirms exactly the fingerprint that was shown, then enables with the acknowledgement', async () => {
    const { user, step2 } = await pairNew();
    await user.click(await step2.findByRole('checkbox', { name: /I understand the risk/ }));
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await screen.findByText('build-box is paired')).toBeVisible();
    const id = mockRunners.pairings[0]?.id ?? '';
    expect(
      writes()
        .slice(-2)
        .map((w) => [w.path, w.body]),
    ).toEqual([
      [`${PAIRINGS}/${id}:confirm`, { fingerprint: PAIRING_FINGERPRINTS.a }],
      ['/api/v1/admin/runners/build-box:enable', { acknowledge: true }],
    ]);
    expect(mockRunners.pairings[0]).toMatchObject({ state: 'confirmed' });
    expect(runner('build-box').enabled).toBe(true);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Check the fingerprint' })).toBeNull();
    });
  });

  it('shows the step-up prompt when the server asks for a recent sign-in, and confirms nothing', async () => {
    const { user, step2 } = await pairNew();
    await user.click(await step2.findByRole('checkbox', { name: /I understand the risk/ }));
    mockState.stepUpRequired = true;
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await step2.findByText("Confirm it's you")).toBeVisible();
    expect(step2.getByRole('link', { name: 'Sign in again' })).toBeVisible();
    expect(mockRunners.pairings[0]).toMatchObject({ state: 'pending' });
    expect(runner('build-box').enabled).toBe(false);
    // After signing in again the same fingerprint is confirmed.
    mockState.stepUpRequired = false;
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await screen.findByText('build-box is paired')).toBeVisible();
  });

  it('does not confirm a second time when only the enable was refused', async () => {
    const { user, step2 } = await pairNew();
    await user.click(await step2.findByRole('checkbox', { name: /I understand the risk/ }));
    let refuse = true;
    server.use(
      http.post('/api/v1/admin/runners/:name\\:enable', () => {
        if (!refuse) return undefined;
        refuse = false;
        return HttpResponse.json(
          {
            type: 'about:blank',
            title: 'Refused',
            status: 409,
            code: 'conflict',
            reason: 'runner_unconfirmed',
          },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }),
    );
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(
      await step2.findByText(/Confirm the machine’s fingerprint first, then enable/),
    ).toBeVisible();
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await screen.findByText('build-box is paired')).toBeVisible();
    expect(writes().filter((w) => w.path.endsWith(':confirm'))).toHaveLength(1);
  });

  it('cancels the pairing: the new runner goes', async () => {
    const { user, step2 } = await pairNew();
    await user.click(step2.getByRole('button', { name: 'Cancel pairing' }));
    expect(await screen.findByText('Pairing cancelled')).toBeVisible();
    expect(lastWrite()?.path).toMatch(/:cancel$/);
    expect(mockRunners.runners.find((r) => r.name === 'build-box')).toBeUndefined();
  });

  it('needs no acknowledgement for a machine that replaces a controller, and leaves the runner as it is', async () => {
    const { user, dialog } = await openAdd();
    await fill(user, dialog, '192.168.1.40', MOCK_PAIRING_CODE);
    await waitFor(() => {
      expect(
        within(dialog.getByLabelText('Replace an existing runner')).getAllByRole('option').length,
      ).toBeGreaterThan(1);
    });
    await user.selectOptions(dialog.getByLabelText('Replace an existing runner'), 'lab-docker');
    await user.click(dialog.getByRole('button', { name: 'Pair' }));
    const step2 = await dialogOf('Check the fingerprint');
    expect(step2.queryByRole('checkbox')).toBeNull();
    await waitFor(() => {
      expect(step2.getByRole('button', { name: 'Confirm and enable' })).toBeEnabled();
    });
    await user.click(step2.getByRole('button', { name: 'Confirm and enable' }));
    expect(await screen.findByText('build-box is paired')).toBeVisible();
    expect(writes().filter((w) => w.path.endsWith(':enable'))).toHaveLength(0);
    expect(runner('lab-docker').enabled).toBe(false);
  });
});

/*
 * The link between Wrapt and a paired machine (OV4c, mockup `rnLinkSub`, `drawerRunner`): one
 * warning line under the state when the link has a problem, and the Connection and Link rows with
 * a note in the drawer. studio-mini is connected, edge-arm refused its version and garage-nuc
 * cannot be reached.
 */
describe('the link', () => {
  const clock = (iso: string): string => {
    const d = new Date(iso);
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  };
  const pairingOfRunner = (name: string) => {
    const found = mockRunners.pairings.find((p) => p.profile === name);
    if (!found) throw new Error(name);
    return found;
  };

  it('puts one warning line under the state of a runner whose link has a problem', async () => {
    await open(URL);
    const edge = await rowOf('edge-arm');
    expect(
      await edge.findByText('Update this runner: it uses an older connection version'),
    ).toBeVisible();
    const garage = await rowOf('garage-nuc');
    expect(await garage.findByText('Wrapt cannot reach 192.168.1.73:8097')).toBeVisible();
    const studio = await rowOf('studio-mini');
    expect(studio.getByText('Online')).toBeVisible();
    expect(studio.queryByText(/Wrapt cannot reach|Update |Another machine/)).toBeNull();
  });

  it('shows no link line for a runner without a link', async () => {
    pairingOfRunner('edge-arm').link = null;
    await open(URL);
    const row = await rowOf('edge-arm');
    expect(await row.findByText('Never connected')).toBeVisible();
    expect(row.queryByText(/Update this runner/)).toBeNull();
  });

  it('shows no link line under a machine that waits for its confirmation', async () => {
    pairingOfRunner('attic-server').link = {
      direction: 'runner_dials',
      state: 'waiting',
      update: null,
      changed_at: '2026-12-02T09:58:00.000Z',
    };
    await open(URL);
    const attic = await rowOf('attic-server');
    expect(await attic.findByText('Waiting for confirmation')).toBeVisible();
    expect(attic.queryByText('Waiting for the runner to connect')).toBeNull();
  });

  it('shows a connected link in the drawer with no note', async () => {
    await open(URL);
    const { drawer } = await openDrawer('studio-mini');
    expect(await drawer.findByText('Connection')).toBeVisible();
    const connection = drawer.getByText('Connection').parentElement;
    if (!connection) throw new Error('Connection has no row');
    expect(connection).toHaveTextContent('Wrapt dials 192.168.1.61:8097');
    expect(within(connection).getByText('192.168.1.61:8097')).toHaveClass('font-mono');
    expect(drawer.getByText(`Connected since ${clock('2026-12-02T08:31:00.000Z')}`)).toBeVisible();
    expect(drawer.queryByText(/Wrapt cannot reach|Update this runner/)).toBeNull();
  });

  it('explains a refused version in the drawer', async () => {
    await open(URL);
    const { drawer } = await openDrawer('edge-arm');
    expect(await drawer.findByText('Connection')).toBeVisible();
    expect(drawer.getByText('Link').nextElementSibling).toHaveTextContent(
      'Update this runner: it uses an older connection version',
    );
    expect(drawer.getByText('Update this runner.')).toBeVisible();
    expect(
      drawer.getByText(
        /Run the installer on the machine again; it connects again by itself\. Its threads wait until then\./,
      ),
    ).toBeVisible();
  });

  it('explains an unreachable machine in the drawer, naming the port', async () => {
    await open(URL);
    const { drawer } = await openDrawer('garage-nuc');
    expect(await drawer.findByText('Wrapt cannot reach 192.168.1.73:8097.')).toBeVisible();
    expect(
      drawer.getByText(
        /Check that the machine is on and on this network, and that port 8097 is open\. Wrapt keeps trying\. Running threads keep running\./,
      ),
    ).toBeVisible();
    expect(drawer.getAllByText('Wrapt cannot reach 192.168.1.73:8097')).toHaveLength(1);
  });

  it('has no Connection row for a confirmed pairing without a link', async () => {
    pairingOfRunner('studio-mini').link = null;
    await open(URL);
    const { drawer } = await openDrawer('studio-mini');
    expect(await drawer.findByRole('heading', { name: 'Paired machine' })).toBeVisible();
    expect(drawer.getByText('Confirmed by')).toBeVisible();
    expect(drawer.queryByText('Connection')).toBeNull();
    expect(drawer.queryByText('Link')).toBeNull();
  });
});
