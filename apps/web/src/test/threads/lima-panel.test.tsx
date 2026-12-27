import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { MOCK_LIMA_RUNNER_KEY, type MockLimaScenario } from '@/mocks/lima-runner';
import { mockRunners } from '@/mocks/runners';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Admin > Runners, the Lima VM on this computer (OV4i; mockup `rnLimaPanel`, `rnlSteps`,
 * `MODALS.rnlima`): each state of the panel, the reasons it cannot be set up here, the Set up Lima
 * dialog with its acknowledgement and step-up, Turn off, and the two places the managed runner
 * shows up in the runner list (the "This Mac" tag and the drawer without Unpair).
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
  localStorage.removeItem(MOCK_LIMA_RUNNER_KEY);
});

const URL = '/admin/threads.runners';
const SETUP = '/api/v1/admin/lima-runner\\:setup';
const DISABLE = '/api/v1/admin/lima-runner\\:disable';

const scenario = (name: MockLimaScenario) => {
  localStorage.setItem(MOCK_LIMA_RUNNER_KEY, name);
};
const panelOf = async () => {
  const region = await screen.findByRole('region', { name: 'Lima VM on this computer' });
  return within(region);
};
/** The panel once the status has loaded (the panel renders nothing before). */
const openPanel = async (name?: MockLimaScenario) => {
  if (name) scenario(name);
  await open(URL);
  return panelOf();
};
const openDialog = async (panel: Awaited<ReturnType<typeof panelOf>>, button = 'Set up Lima') => {
  const user = userEvent.setup();
  await user.click(panel.getByRole('button', { name: button }));
  const dialog = within(await screen.findByRole('dialog', { name: 'Set up Lima' }));
  return { user, dialog };
};
/** Each step's row reads its name and then its state (a tick, a cross or a dot comes before the name). */
const expectSteps = (items: HTMLElement[], rows: readonly string[]) => {
  expect(items).toHaveLength(rows.length);
  rows.forEach((row, index) => {
    expect(items[index]).toHaveTextContent(row);
  });
};
const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

describe('off', () => {
  it('says what the VM is, lists it, and offers Set up Lima', async () => {
    const panel = await openPanel();
    expect(panel.getByRole('heading', { name: 'Lima VM on this computer' })).toBeVisible();
    expect(panel.getByText('Threads in a Linux VM on this Mac')).toBeVisible();
    expect(
      panel.getByText(
        'A Linux virtual machine on this Mac. Threads run in containers inside it, apart from your files.',
      ),
    ).toBeVisible();
    expect(panel.getByText('wrapt-lima')).toBeVisible();
    expect(panel.getByText('4 CPUs · 8 GB memory · 60 GB disk')).toBeVisible();
    expect(panel.getByText('Built from the source on this Mac')).toBeVisible();
    expect(panel.getByRole('button', { name: 'Set up Lima' })).toBeVisible();
    // Off has no state pill, no steps and no Runner row.
    expect(panel.queryByRole('list', { name: 'Setup steps' })).toBeNull();
    expect(panel.queryByText('Runner')).toBeNull();
  });

  it('names a published thread image', async () => {
    const panel = await openPanel('published');
    expect(await panel.findByText('A published thread image')).toBeVisible();
  });

  it('does not read the Lima status on another admin screen', async () => {
    const reads: string[] = [];
    const record = ({ request }: { request: Request }) => {
      reads.push(new globalThis.URL(request.url).pathname);
    };
    server.events.on('request:start', record);
    await open('/admin/threads.pool');
    await screen.findByRole('heading', { level: 2, name: 'Account pool' });
    server.events.removeListener('request:start', record);
    expect(reads.length).toBeGreaterThan(0);
    expect(reads.filter((path) => path.includes('lima-runner'))).toEqual([]);
  });
});

describe('not possible here', () => {
  it('shows a Mac-only reason as one quiet line, with no button', async () => {
    const panel = await openPanel('unsupported_os');
    expect(
      await panel.findByText(
        'A Lima VM on this computer is for Macs. Add another kind of runner with Add a machine.',
      ),
    ).toBeVisible();
    expect(panel.queryByRole('button')).toBeNull();
    expect(panel.queryByRole('alert')).toBeNull();
  });

  it.each([
    ['unsupported_mac', 'The Lima VM needs a Mac with Apple silicon.'],
    [
      'no_virtualization',
      'This Mac cannot run virtual machines. Virtualization is off or not available here.',
    ],
    [
      'lima_missing',
      'Lima is not installed on this Mac. Coming later: the Wrapt installer for Mac sets it up.',
    ],
    ['lima_version', 'Wrapt needs Lima 2.2 or later (before 3). This Mac has 1.2.1.'],
    [
      'thread_image_unavailable',
      'This install has no thread image to put in the VM yet. It comes with a published release.',
    ],
  ] as const)(
    'shows the server’s sentence for %s as a note, with no button',
    async (code, text) => {
      const panel = await openPanel(code);
      expect(await panel.findByText(text)).toBeVisible();
      expect(panel.queryByRole('button', { name: 'Set up Lima' })).toBeNull();
      expect(panel.queryByRole('list', { name: 'Setup steps' })).toBeNull();
    },
  );
});

describe('setting up', () => {
  it('lists the six steps with what each is doing, and says it can take a while', async () => {
    const panel = await openPanel('setting_up');
    const steps = within(await panel.findByRole('list', { name: 'Setup steps' }));
    const items = steps.getAllByRole('listitem');
    expectSteps(items, [
      'Check LimaDone',
      'Create the virtual machineDone',
      'Limit what the VM can reach on this MacDone',
      'Start the image mirrorDone',
      'Put the thread image in the VMRunning · 4 min',
      'Add the runnerWaiting',
    ]);
    expect(panel.getByText('Setting up')).toBeVisible();
    expect(
      panel.getByText('This can take a while the first time: the thread image is built in the VM.'),
    ).toBeVisible();
    // No cancel, and nothing to start again.
    expect(panel.queryByRole('button')).toBeNull();
  });
});

describe('failed', () => {
  it('marks the failed step, says why, and offers Try again', async () => {
    const panel = await openPanel('failed');
    const steps = within(await panel.findByRole('list', { name: 'Setup steps' }));
    expectSteps(steps.getAllByRole('listitem'), [
      'Check LimaDone',
      'Create the virtual machineDone',
      'Limit what the VM can reach on this MacDone',
      'Start the image mirrorDone',
      'Put the thread image in the VMFailed',
      'Add the runnerWaiting',
    ]);
    const alert = within(panel.getByRole('alert'));
    expect(alert.getByText('Put the thread image in the VM did not finish.')).toBeVisible();
    expect(panel.getByRole('alert')).toHaveTextContent(
      'The VM has 9 GB free; building the thread image needs 13 GB. Free space in the VM, or make its disk larger, then try again.',
    );
    // The failed step and the header pill both say Failed.
    expect(panel.getAllByText('Failed')).toHaveLength(2);
    // A setup that did not finish leaves the phase off: the way on is Try again, not Turn off.
    expect(panel.getByRole('button', { name: 'Try again' })).toBeVisible();
    expect(panel.queryByRole('button', { name: 'Turn off' })).toBeNull();
  });

  it('a runner that stopped offers Turn off, not Try again, and Turn off asks for the disable', async () => {
    let posted = 0;
    server.use(
      http.post(DISABLE, () => {
        posted += 1;
        return undefined;
      }),
    );
    const panel = await openPanel('controller_failed');
    expect(await panel.findByText('The runner stopped.')).toBeVisible();
    expect(panel.getByRole('alert')).toHaveTextContent('The VM is not running.');
    expect(panel.getByText('Turn it off, then set it up again.')).toBeVisible();
    expect(panel.queryByRole('button', { name: 'Try again' })).toBeNull();
    expect(panel.queryByRole('list', { name: 'Setup steps' })).toBeNull();
    const user = userEvent.setup();
    await user.click(panel.getByRole('button', { name: 'Turn off' }));
    expect(await panel.findByRole('button', { name: 'Set up Lima' })).toBeVisible();
    expect(posted).toBe(1);
    expect(panel.queryByText('The runner stopped.')).toBeNull();
  });

  it('opens the same dialog from Try again', async () => {
    const panel = await openPanel('failed');
    const { dialog } = await openDialog(panel, 'Try again');
    expect(dialog.getByRole('button', { name: 'Set up' })).toBeDisabled();
  });
});

describe('starting and running', () => {
  it('says the runner is starting, and lists it first', async () => {
    const panel = await openPanel('starting');
    expect(
      await panel.findByText('The runner is starting. It shows as Online once it has connected.'),
    ).toBeVisible();
    expect(panel.getByText('Starting')).toBeVisible();
    const labels = panel.getAllByRole('term').map((t) => t.textContent);
    expect(labels).toEqual(['Runner', 'VM', 'Size', 'Thread image']);
    expect(panel.getByText('managed-lima')).toBeVisible();
    expect(panel.queryByRole('button')).toBeNull();
  });

  it('shows Open runner and Turn off, and the table’s state pill', async () => {
    const panel = await openPanel('running');
    expect(await panel.findByRole('button', { name: 'Open runner' })).toBeVisible();
    expect(panel.getByRole('button', { name: 'Turn off' })).toBeVisible();
    expect(
      panel.getByText(
        'Turn off stops the runner. The VM keeps running, so suspended threads can resume.',
      ),
    ).toBeVisible();
    // The same pill the table row shows for the profile.
    const row = within(await screen.findByRole('row', { name: 'Open managed-lima' }));
    expect(row.getByText('Online')).toBeVisible();
    expect(panel.getByText('Online')).toBeVisible();
  });

  it('opens the runner drawer from Open runner', async () => {
    const panel = await openPanel('running');
    const user = userEvent.setup();
    await user.click(await panel.findByRole('button', { name: 'Open runner' }));
    expect(await screen.findByRole('dialog', { name: 'managed-lima' })).toBeVisible();
  });
});

describe('Turn off', () => {
  it('posts :disable, and the runner goes off and leaves the list', async () => {
    let posted = 0;
    server.use(
      http.post(DISABLE, () => {
        posted += 1;
        return undefined;
      }),
    );
    const panel = await openPanel('running');
    const user = userEvent.setup();
    await user.click(await panel.findByRole('button', { name: 'Turn off' }));
    expect(await panel.findByRole('button', { name: 'Set up Lima' })).toBeVisible();
    expect(posted).toBe(1);
    expect(panel.queryByRole('button', { name: 'Turn off' })).toBeNull();
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: 'Open managed-lima' })).toBeNull();
    });
  });

  it('asks for a recent sign-in in the panel, and keeps the runner on', async () => {
    const panel = await openPanel('running');
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await user.click(await panel.findByRole('button', { name: 'Turn off' }));
    expect(await panel.findByText("Confirm it's you")).toBeVisible();
    expect(panel.getByRole('link', { name: 'Sign in again' })).toBeVisible();
    expect(panel.getByRole('button', { name: 'Turn off' })).toBeVisible();
    expect(panel.queryByText('Stopping the runner…')).toBeNull();
  });

  it('shows the stopping state while it stops', async () => {
    const panel = await openPanel('stopping');
    expect(await panel.findByText('Stopping the runner…')).toBeVisible();
    expect(panel.getByRole('status')).toHaveTextContent('Stopping the runner…');
    expect(panel.getByText('Stopping')).toBeVisible();
    expect(panel.getByText('wrapt-lima')).toBeVisible();
  });
});

describe('the Set up Lima dialog', () => {
  it('asks for the sizes, warns about sharing, and needs the box ticked', async () => {
    const panel = await openPanel();
    const { user, dialog } = await openDialog(panel);
    expect(dialog.getByText('A Linux virtual machine on this Mac for threads.')).toBeVisible();
    expect(dialog.getByLabelText('CPUs')).toHaveValue(4);
    expect(dialog.getByLabelText('Memory in GB')).toHaveValue(8);
    expect(dialog.getByLabelText('Disk in GB')).toHaveValue(60);
    expect(dialog.getByText('An existing VM keeps its size.')).toBeVisible();
    expect(
      dialog.getByText(
        'Threads of different people share this VM, so one can reach another’s data.',
      ),
    ).toBeVisible();
    const submit = dialog.getByRole('button', { name: 'Set up' });
    expect(submit).toBeDisabled();
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    expect(submit).toBeEnabled();
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    expect(submit).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Set up Lima' })).toBeNull();
    });
  });

  it('posts :setup with the acknowledgement and the sizes, closes and says so', async () => {
    let body: unknown;
    server.use(
      http.post(SETUP, async ({ request }) => {
        body = await request.clone().json();
        return undefined;
      }),
    );
    const panel = await openPanel();
    const { user, dialog } = await openDialog(panel);
    await user.clear(dialog.getByLabelText('CPUs'));
    await user.type(dialog.getByLabelText('CPUs'), '6');
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    await user.click(dialog.getByRole('button', { name: 'Set up' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Set up Lima' })).toBeNull();
    });
    expect(body).toEqual({ acknowledge: true, cpus: 6, memory_gib: 8, disk_gib: 60 });
    expect(await screen.findByText('Setting up Lima')).toBeVisible();
    // The panel moves on to the steps.
    expect(await panel.findByRole('list', { name: 'Setup steps' })).toBeVisible();
  });

  it('shows the sign-in prompt inside the dialog when a recent sign-in is missing', async () => {
    const panel = await openPanel();
    const { user, dialog } = await openDialog(panel);
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    mockState.stepUpRequired = true;
    await user.click(dialog.getByRole('button', { name: 'Set up' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
    expect(dialog.getByRole('link', { name: 'Sign in again' })).toBeVisible();
    // Nothing was set up, and the dialog stays open with what was typed.
    expect(screen.getByRole('dialog', { name: 'Set up Lima' })).toBeVisible();
    mockState.stepUpRequired = false;
    await user.click(dialog.getByRole('button', { name: 'Set up' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Set up Lima' })).toBeNull();
    });
  });

  it('shows the server’s sentence when the Mac cannot do it', async () => {
    const panel = await openPanel();
    server.use(
      http.post(SETUP, () =>
        problemBody(409, 'conflict', {
          detail:
            'Lima is not installed on this Mac. Coming later: the Wrapt installer for Mac sets it up.',
          reason: 'lima_missing',
          reasons: [{ code: 'lima_missing', message: 'Lima is not installed on this Mac.' }],
        }),
      ),
    );
    const { user, dialog } = await openDialog(panel);
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    await user.click(dialog.getByRole('button', { name: 'Set up' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'Lima is not installed on this Mac. Coming later',
    );
    expect(screen.getByRole('dialog', { name: 'Set up Lima' })).toBeVisible();
  });

  it('shows a size out of range next to its field', async () => {
    const panel = await openPanel();
    const { user, dialog } = await openDialog(panel);
    await user.clear(dialog.getByLabelText('CPUs'));
    await user.type(dialog.getByLabelText('CPUs'), '99');
    await user.click(
      dialog.getByRole('checkbox', { name: 'I understand the risk and accept it for this runner' }),
    );
    await user.click(dialog.getByRole('button', { name: 'Set up' }));
    expect(await dialog.findByText('CPUs must be from 1 to 64.')).toBeVisible();
    expect(screen.getByRole('dialog', { name: 'Set up Lima' })).toBeVisible();
  });
});

describe('in the runner list', () => {
  const addManaged = (name: string) => {
    const base = mockRunners.runners.find((r) => r.name === 'default');
    if (!base) throw new Error('default');
    mockRunners.runners.push({ ...base, name, implicit: false });
  };
  const openDrawer = async (name: string) => {
    const user = userEvent.setup();
    await user.click(await screen.findByRole('row', { name: `Open ${name}` }));
    return within(await screen.findByRole('dialog', { name }));
  };

  it('tags the managed-lima row with This Mac, and no other', async () => {
    scenario('running');
    await open(URL);
    const lima = within(await screen.findByRole('row', { name: 'Open managed-lima' }));
    expect(lima.getByText('This Mac')).toBeVisible();
    const other = within(await screen.findByRole('row', { name: 'Open default' }));
    expect(other.queryByText('This Mac')).toBeNull();
  });

  it('has no Unpair in the managed-lima drawer, and says why', async () => {
    scenario('running');
    await open(URL);
    const drawer = await openDrawer('managed-lima');
    expect(
      await drawer.findByText(
        /Wrapt manages this runner on this computer, so it cannot be unpaired\. Turn it off from the Lima VM panel\./,
      ),
    ).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Unpair' })).toBeNull();
    // Disable, drain and the rest stay.
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeVisible();
  });

  it('has no Unpair in the managed-local drawer either, without the Lima hint', async () => {
    addManaged('managed-local');
    await open(URL);
    const drawer = await openDrawer('managed-local');
    expect(
      await drawer.findByText(
        'Wrapt manages this runner on this computer, so it cannot be unpaired.',
      ),
    ).toBeVisible();
    expect(drawer.queryByText(/Turn it off from the Lima VM panel/)).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Unpair' })).toBeNull();
  });

  it('keeps Unpair for another runner', async () => {
    await open(URL);
    const drawer = await openDrawer('k8s-prod');
    expect(await drawer.findByRole('button', { name: 'Unpair' })).toBeVisible();
    expect(drawer.queryByText(/cannot be unpaired/)).toBeNull();
  });
});
