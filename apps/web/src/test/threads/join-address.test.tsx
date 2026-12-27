import type { RunnerJoin, RunnerPairing } from '@wrapt/api-client/platform';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockRunners } from '@/mocks/runners';
import { SERVER_CLOCK, SERVER_FINGERPRINT, helmLine } from '@/mocks/runner-servers-fixtures';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Servers made from Wrapt on a laptop (mockup `laptop-servers.js`): the address step of AWS and
 * Kubernetes ("Paste the server’s address", Connect, the connection line, Change the address),
 * the DigitalOcean progress with its fourth step, and the Recovery Console hint. Wrapt has no
 * stable address here, so the server dials the machine and the person pastes where it is.
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
});

const PAGE = '/admin/threads.runners';
const SERVERS = '/api/v1/admin/runner-servers';
const ADDRESS = '/api/v1/admin/runner-pairing-tokens/:id\\:address';
const JOIN = '/api/v1/admin/runner-pairing-tokens/:id/join';
const addressWrites = () => mockRunners.writes.filter((w) => w.path.endsWith(':address'));
const dialogOf = async (name: string) => within(await screen.findByRole('dialog', { name }));
type User = ReturnType<typeof userEvent.setup>;
type Dialog = Awaited<ReturnType<typeof dialogOf>>;

const paragraph = (dialog: Dialog, text: string) =>
  dialog.getByText((_, element) => element?.tagName === 'P' && element.textContent.includes(text));

const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

const openChoice = async (title: string, heading: string) => {
  await open(PAGE);
  const user = userEvent.setup();
  await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
  const choices = await dialogOf('Add a machine');
  const radio = choices.getByRole('radio', { name: title });
  await waitFor(() => {
    expect(radio).toBeEnabled();
  });
  await user.click(radio);
  await user.click(choices.getByRole('button', { name: 'Continue' }));
  return { user, form: await dialogOf(heading) };
};

const addPending = (name: string, address: string): RunnerPairing => {
  const pairing: RunnerPairing = {
    id: `019b0000-0000-7000-8000-${String(900 + mockRunners.pairings.length).padStart(12, '0')}`,
    state: 'pending',
    method: 'token',
    profile: name,
    adopting: false,
    fingerprint: SERVER_FINGERPRINT,
    hostname: name,
    address,
    kind: 'docker',
    backend_identity: `docker:daemon-${name}`,
    created_at: SERVER_CLOCK,
    created_by: null,
    confirmed_at: null,
    confirmed_by: null,
  };
  mockRunners.pairings.unshift(pairing);
  return pairing;
};

/** What the server answers for the join, whatever the mock holds. */
const joinIs = (state: RunnerJoin['state'], address = '198.51.100.20:8097') => {
  server.use(
    http.get(JOIN, ({ params }) =>
      HttpResponse.json({
        token_id: String(params['id']),
        address,
        state,
        expires_at: '2026-12-04T10:00:00.000Z',
      }),
    ),
  );
};

/** AWS on a laptop, after Open AWS: the address step. */
const awsAddressStep = async () => {
  mockRunners.cloudAvailability = 'no_address';
  const opened = vi.spyOn(window, 'open').mockReturnValue(null);
  const { user, form } = await openChoice('AWS', 'AWS');
  await user.type(form.getByLabelText('Name'), 'aws-ci-2');
  await user.click(form.getByRole('button', { name: 'Open AWS' }));
  const step = await dialogOf('AWS');
  await step.findByLabelText('Server address');
  return { user, step, opened };
};
/** Matches a state line of the address step whole: the address in it is set in monospace. */
const stateLine =
  (text: string | RegExp) =>
  (_: string, element: Element | null): boolean =>
    element?.tagName === 'SPAN' &&
    (typeof text === 'string' ? element.textContent === text : text.test(element.textContent));

/** Whether a state line sits in a warning note (the warn tint) rather than a plain one. */
const warned = (line: HTMLElement): boolean =>
  line.closest('div')?.className.includes('var(--warn)') === true;

const connect = async (user: User, step: Dialog, address: string) => {
  await user.type(step.getByLabelText('Server address'), address);
  await user.click(step.getByRole('button', { name: 'Connect' }));
};

describe('AWS on a laptop: the address step', () => {
  it('says on the form that Wrapt connects on port 8097', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { form } = await openChoice('AWS', 'AWS');
    expect(
      form.getByText(
        /works for 60 minutes\. Wrapt connects to the server on port 8097; the stack opens only that port\./,
      ),
    ).toBeVisible();
  });

  it('keeps the form’s note as it was when Wrapt has a stable address', async () => {
    const { form } = await openChoice('AWS', 'AWS');
    expect(form.getByText(/Wrapt never gets access to your AWS account\./)).toBeVisible();
    expect(form.queryByText(/port 8097/)).toBeNull();
  });

  it('asks for the address after Open AWS, with the Outputs hint and no Connect yet sent', async () => {
    const { step, opened } = await awsAddressStep();
    expect(opened).toHaveBeenCalledTimes(1);
    const steps = step.getAllByRole('listitem');
    expect(steps.map((s) => s.textContent.replace(/^[\d✓]+/, ''))).toEqual([
      'Paste the server’s address',
      'Waiting for it to pair',
    ]);
    expect(steps[0]).toHaveAttribute('aria-current', 'step');
    expect(
      paragraph(step, 'When the stack is created, open its Outputs tab and copy PublicIp.'),
    ).toBeVisible();
    const field = step.getByLabelText('Server address');
    expect(field).toHaveAttribute('placeholder', '198.51.100.20');
    expect(field).not.toHaveAttribute('readonly');
    expect(step.getByRole('button', { name: 'Connect' })).toBeVisible();
    expect(
      step.getByText('The AWS page is open in another tab. Create the stack there.'),
    ).toBeVisible();
    expect(step.getByText('Close', { selector: 'button' })).toBeVisible();
    expect(addressWrites()).toHaveLength(0);
  });

  it('opens AWS again without creating anything more', async () => {
    const { user, step, opened } = await awsAddressStep();
    await user.click(step.getByRole('button', { name: 'Open AWS again' }));
    expect(opened).toHaveBeenCalledTimes(2);
    expect(mockRunners.writes.filter((w) => w.path === SERVERS)).toHaveLength(1);
  });

  it('posts the address and says Wrapt is connecting to it, with the port', async () => {
    const { user, step } = await awsAddressStep();
    await connect(user, step, '198.51.100.20');
    expect(await step.findByText(stateLine('Connecting to 198.51.100.20:8097…'))).toBeVisible();
    expect(addressWrites()).toHaveLength(1);
    expect(addressWrites()[0]?.body).toEqual({ address: '198.51.100.20' });
    expect(addressWrites()[0]?.idempotencyKey).toBeTruthy();
    const id = mockRunners.servers.at(-1)?.view.join?.token_id ?? '';
    expect(addressWrites()[0]?.path).toBe(`/api/v1/admin/runner-pairing-tokens/${id}:address`);
    expect(step.getByLabelText('Server address')).toHaveAttribute('readonly');
    expect(step.getByRole('button', { name: 'Change the address' })).toBeVisible();
    expect(step.queryByRole('button', { name: 'Connect' })).toBeNull();
    const steps = step.getAllByRole('listitem');
    expect(steps[1]).toHaveAttribute('aria-current', 'step');
  });

  it.each([
    [
      'unreachable',
      'Wrapt cannot reach 198.51.100.20:8097 yet. The server may still be installing the runner; Wrapt keeps trying until the link expires.',
    ],
    ['refused', 'Something else answered at 198.51.100.20:8097. Check the address.'],
    ['expired', 'The link expired before the server paired. Destroy it and create a new one.'],
  ] as const)('says the %s state in the mockup’s words', async (state, line) => {
    joinIs(state);
    const { user, step } = await awsAddressStep();
    await connect(user, step, '198.51.100.20');
    expect(await step.findByText(stateLine(line))).toBeVisible();
    expect(warned(step.getByText(stateLine(line)))).toBe(true);
    expect(step.getByRole('button', { name: 'Change the address' })).toBeVisible();
  });

  it('keeps Connect and Change the address in the bordered row and sets the address in monospace', async () => {
    const { user, step } = await awsAddressStep();
    // The mockup's link row, the one Open AWS again sits in.
    expect(step.getByRole('button', { name: 'Connect' }).parentElement).toHaveClass('border-line');
    await connect(user, step, '198.51.100.20');
    const line = await step.findByText(stateLine('Connecting to 198.51.100.20:8097…'));
    expect(within(line).getByText('198.51.100.20:8097')).toHaveClass('font-mono');
    expect(step.getByRole('button', { name: 'Change the address' }).parentElement).toHaveClass(
      'border-line',
    );
  });

  it('says a server Wrapt got through to is connected, as news rather than a warning', async () => {
    joinIs('joined');
    const { user, step } = await awsAddressStep();
    await connect(user, step, '198.51.100.20');
    const line = await step.findByText(
      stateLine('Connected to 198.51.100.20:8097. Waiting for the runner to pair.'),
    );
    expect(warned(line)).toBe(false);
  });

  it('says the address the server returned, not the one that was typed', async () => {
    joinIs('unreachable', 'box.example:9000');
    const { user, step } = await awsAddressStep();
    await connect(user, step, 'box.example:9000');
    expect(
      await step.findByText(stateLine(/^Wrapt cannot reach box\.example:9000 yet\./)),
    ).toBeVisible();
  });

  it('returns to the field with Change the address, and posts the new address', async () => {
    const { user, step } = await awsAddressStep();
    await connect(user, step, '198.51.100.20');
    await user.click(await step.findByRole('button', { name: 'Change the address' }));
    const field = step.getByLabelText('Server address');
    expect(field).not.toHaveAttribute('readonly');
    expect(field).toHaveValue('198.51.100.20');
    expect(step.getByRole('button', { name: 'Connect' })).toBeVisible();
    expect(step.queryByText(stateLine('Connecting to 198.51.100.20:8097…'))).toBeNull();
    await user.clear(field);
    await user.type(field, '198.51.100.21');
    await user.click(step.getByRole('button', { name: 'Connect' }));
    expect(await step.findByText(stateLine('Connecting to 198.51.100.21:8097…'))).toBeVisible();
    expect(addressWrites().map((w) => w.body)).toEqual([
      { address: '198.51.100.20' },
      { address: '198.51.100.21' },
    ]);
  });

  it('goes to Check the fingerprint with the AWS hint when the machine has paired', async () => {
    const { user, step } = await awsAddressStep();
    addPending('aws-ci-2', '198.51.100.20');
    await connect(user, step, '198.51.100.20');
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('aws-ci-2 is paired but not enabled.')).toBeVisible();
    expect(
      paragraph(
        step2,
        'In AWS: the instance → Actions → Monitor and troubleshoot → Get system log and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
  });

  it('shows the server’s sentence when the token was used or has expired', async () => {
    const detail = 'This server’s one-time token was used or has expired. Create the server again.';
    server.use(http.post(ADDRESS, () => problemBody(409, 'conflict', { detail })));
    const { user, step } = await awsAddressStep();
    await connect(user, step, '198.51.100.20');
    expect(await step.findByText(detail)).toBeVisible();
    expect(step.getByRole('button', { name: 'Connect' })).toBeVisible();
    expect(step.getByLabelText('Server address')).not.toHaveAttribute('readonly');
  });

  it('shows the server’s sentence for an address that is refused', async () => {
    const message = 'Use the server’s host name or IP address, with a port when it is not 8097.';
    const { user, step } = await awsAddressStep();
    await connect(user, step, 'not a host');
    expect(await step.findByText(message)).toBeVisible();
    expect(step.getByRole('button', { name: 'Connect' })).toBeVisible();
  });

  it('asks for a recent sign-in before it sends the address', async () => {
    const { user, step } = await awsAddressStep();
    mockState.stepUpRequired = true;
    await connect(user, step, '198.51.100.20');
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });

  it('Close ends the dialog', async () => {
    const { user, step } = await awsAddressStep();
    await user.click(step.getByText('Close', { selector: 'button' }));
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});

describe('Kubernetes on a laptop', () => {
  const createHelm = async (user: User, form: Dialog) => {
    await user.type(form.getByLabelText('Name'), 'k8s-build');
    await user.click(form.getByRole('button', { name: 'Create the Helm command' }));
    await form.findByText(/helm install wrapt-runner-k8s-build/);
  };

  it('shows the Helm line for this computer and says to run it here', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    expect(form.getByText(/--set linkService=LoadBalancer/)).toBeVisible();
    expect(form.queryByText(/--set server=/)).toBeNull();
    expect(
      paragraph(
        form,
        'Run it on this computer, in the folder with the token file wrapt-pairing-token, then delete the file. The token is not in the command.',
      ),
    ).toBeVisible();
    expect(form.getByText('The token works once and expires in 60 minutes.')).toBeVisible();
  });

  it('leads from I have run it to the address step with the kubectl line', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    await user.click(form.getByRole('button', { name: 'I have run it' }));
    const step = await dialogOf('A Kubernetes cluster');
    await step.findByLabelText('Server address');
    expect(
      paragraph(
        step,
        'Run kubectl -n wrapt-runner-k8s-build get service wrapt-runner-link and copy its EXTERNAL-IP.',
      ),
    ).toBeVisible();
    expect(step.getByLabelText('Server address')).toHaveAttribute('placeholder', '203.0.113.50');
    expect(step.queryByRole('button', { name: 'Open AWS again' })).toBeNull();
    await user.type(step.getByLabelText('Server address'), '203.0.113.50');
    await user.click(step.getByRole('button', { name: 'Connect' }));
    expect(await step.findByText(stateLine('Connecting to 203.0.113.50:8097…'))).toBeVisible();
    const id = mockRunners.joins.keys().next().value;
    expect(addressWrites()[0]?.path).toBe(
      `/api/v1/admin/runner-pairing-tokens/${String(id)}:address`,
    );
    expect(addressWrites()[0]?.body).toEqual({ address: '203.0.113.50' });
  });

  it('goes to Check the fingerprint with the kubectl hint when the cluster has paired', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    addPending('k8s-build', 'a pod in the cluster');
    await user.click(form.getByRole('button', { name: 'I have run it' }));
    const step = await dialogOf('A Kubernetes cluster');
    await user.type(await step.findByLabelText('Server address'), '203.0.113.50');
    await user.click(step.getByRole('button', { name: 'Connect' }));
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('Kubernetes')).toBeVisible();
    expect(
      paragraph(
        step2,
        'kubectl -n wrapt-runner-k8s-build exec deploy/wrapt-runner -- wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
  });
});

describe('Kubernetes on a Wrapt with a stable address', () => {
  it('waits for the cluster to pair, with no address step, though the token has an id', async () => {
    // The server names the token in both modes: only a Wrapt with no stable address asks where
    // the cluster is.
    server.use(
      http.post('/api/v1/admin/runner-pairing-tokens\\:helm', () =>
        HttpResponse.json(
          {
            token: 'wrpt_pair_Hm4Qz8TnVx2Lc7Ws',
            expires_at: '2026-12-04T10:00:00.000Z',
            helm_command: helmLine('k8s-build'),
            id: '019b0000-0000-7000-8000-0000000009aa',
          },
          { status: 201, headers: { 'Cache-Control': 'no-store' } },
        ),
      ),
    );
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await user.type(form.getByLabelText('Name'), 'k8s-build');
    await user.click(form.getByRole('button', { name: 'Create the Helm command' }));
    await form.findByText(/helm install wrapt-runner-k8s-build/);
    expect(
      paragraph(
        form,
        'Run it in the folder with the token file wrapt-pairing-token, then delete the file. The token is not in the command.',
      ),
    ).toBeVisible();
    await user.click(form.getByRole('button', { name: 'I have run it' }));
    const step = await dialogOf('A Kubernetes cluster');
    expect(
      await step.findByText(
        'Waiting for the cluster to pair. The token works once and expires in 60 minutes.',
      ),
    ).toBeVisible();
    expect(step.queryByLabelText('Server address')).toBeNull();
    expect(addressWrites()).toHaveLength(0);
  });
});

describe('DigitalOcean on a laptop', () => {
  const openDo = async () => {
    mockRunners.cloudAvailability = 'no_address';
    const opened = await openChoice('DigitalOcean', 'DigitalOcean');
    await opened.form.findByRole('option', { name: 'New York 3 (nyc3)' });
    return opened;
  };

  it('shows four steps with Connecting to the server, the port note and the keep-open note', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await user.click(form.getByRole('button', { name: 'Create server' }));
    const progress = await dialogOf('Creating do-build-3');
    const steps = await progress.findAllByRole('listitem');
    expect(steps.map((s) => s.textContent.replace(/^[\d✓]+/, ''))).toEqual([
      'Creating the server',
      'Installing the runner (a few minutes)',
      'Connecting to the server',
    ]);
    expect(
      await progress.findByText(
        'Only port 8097 is open: DigitalOcean’s firewall blocks everything else. Wrapt connects to the server on that port.',
      ),
    ).toBeVisible();
    expect(
      progress.getByText('Keep Wrapt open on this computer until the runner pairs.'),
    ).toBeVisible();
    expect(progress.queryByText(/You can close this/)).toBeNull();
    expect(progress.queryByText('Waiting for it to pair')).toBeNull();
    expect(progress.getByText('Close', { selector: 'button' })).toBeVisible();
  });

  it('goes to Check the fingerprint with the Recovery Console hint', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    addPending('do-build-3', '203.0.113.40');
    server.use(
      http.get(`${SERVERS}/:id`, ({ params }) =>
        params['id'] === 'options'
          ? undefined
          : HttpResponse.json({
              id: String(params['id']),
              name: 'do-build-3',
              provider: 'digitalocean',
              region: 'nyc3',
              size: 's-4vcpu-8gb',
              state: 'running',
              firewall_port: 8097,
              profiles: ['do-build-3'],
              created_at: SERVER_CLOCK,
              pairing: { state: 'pending', fingerprint: SERVER_FINGERPRINT },
            }),
      ),
    );
    await user.click(form.getByRole('button', { name: 'Create server' }));
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('do-build-3 is paired but not enabled.')).toBeVisible();
    expect(
      paragraph(
        step2,
        'In DigitalOcean, open the droplet’s Recovery Console (the firewall closes SSH). The fingerprint is on the screen; or sign in and run sudo wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
    expect(step2.queryByText(/open the droplet’s Console/)).toBeNull();
  });
});
