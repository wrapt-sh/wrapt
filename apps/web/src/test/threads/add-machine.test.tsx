import type { RunnerPairing } from '@wrapt/api-client/platform';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockRunners } from '@/mocks/runners';
import {
  ORG_CONNECTION_ID,
  OWN_CONNECTION_ID,
  SERVER_CLOCK,
  SERVER_FINGERPRINT,
} from '@/mocks/runner-servers-fixtures';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Add a machine with its six choices (OV4d; mockup `cloud-runners.js`): the first step, a machine
 * you control, Advanced (the hand-entered runner), DigitalOcean, AWS, another cloud provider and
 * a Kubernetes cluster, each ending at "Check the fingerprint" with its own hint. Admin >
 * Runners has one button, "Add a machine".
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const PAGE = '/admin/threads.runners';
const SERVERS = '/api/v1/admin/runner-servers';
const writes = (path?: string) =>
  mockRunners.writes.filter((w) => path === undefined || w.path === path);
const dialogOf = async (name: string) => within(await screen.findByRole('dialog', { name }));
type User = ReturnType<typeof userEvent.setup>;
type Dialog = Awaited<ReturnType<typeof dialogOf>>;

/** The paragraph whose whole text holds `text` (its parts may sit in several elements). */
const paragraph = (dialog: Dialog, text: string) =>
  dialog.getByText((_, element) => element?.tagName === 'P' && element.textContent.includes(text));

/**
 * Replaces `window.location` with an object that keeps the real origin (the handlers of the mock
 * server and the requests resolve against it) and has a `assign` to watch. It is a plain object
 * with explicit fields: jsdom's own `Location` cannot be navigated.
 */
const stubLocation = (path: string, search: string) => {
  const { origin, protocol, host, hostname, port } = window.location;
  const assign = vi.fn();
  vi.stubGlobal('location', {
    origin,
    protocol,
    host,
    hostname,
    port,
    href: `${origin}${path}${search}`,
    pathname: path,
    search,
    hash: '',
    assign,
  });
  return assign;
};

const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

const ADVANCED = 'Advanced: connect a Docker host or a Kubernetes cluster with your own settings';
const TITLES = [
  'A machine you control',
  'DigitalOcean',
  'AWS',
  'Another cloud provider',
  'A Kubernetes cluster',
  'A temporary cloud runner',
  ADVANCED,
];

const openChoices = async () => {
  await open(PAGE);
  const user = userEvent.setup();
  await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
  return { user, choices: await dialogOf('Add a machine') };
};
/** Picks a card (once the options are known, it is enabled) and goes on. */
const choose = async (user: User, choices: Dialog, name: string) => {
  const radio = choices.getByRole('radio', { name });
  await waitFor(() => {
    expect(radio).toBeEnabled();
  });
  await user.click(radio);
  await user.click(choices.getByRole('button', { name: 'Continue' }));
};
const openChoice = async (title: string, heading: string) => {
  const { user, choices } = await openChoices();
  await choose(user, choices, title);
  return { user, form: await dialogOf(heading) };
};

/**
 * A new machine's pending pairing, as the machine's first call makes it. The runner profile is
 * left out: the mock refuses a server whose name a runner already has.
 */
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

const readBlob = (blob: Blob): Promise<string> =>
  new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      resolve(typeof reader.result === 'string' ? reader.result : '');
    };
    reader.onerror = () => {
      reject(new Error('unreadable'));
    };
    reader.readAsText(blob);
  });

describe('the header', () => {
  it('has Add a machine and no New runner', async () => {
    await open(PAGE);
    expect(await screen.findByRole('button', { name: 'Add a machine' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'New runner' })).toBeNull();
  });
});

describe('the first step', () => {
  it('asks where threads run, with the seven choices in order and the first picked', async () => {
    const { choices } = await openChoices();
    expect(choices.getByText('Where should threads run?')).toBeVisible();
    const group = within(choices.getByRole('radiogroup', { name: 'Where it runs' }));
    const radios = group.getAllByRole('radio');
    expect(radios).toHaveLength(7);
    TITLES.forEach((title, i) => {
      expect(radios[i]).toHaveAccessibleName(title);
    });
    expect(radios[0]).toBeChecked();
    expect(radios[1]).not.toBeChecked();
    expect(choices.getByRole('button', { name: 'Cancel' })).toBeVisible();
    expect(choices.getByRole('button', { name: 'Continue' })).toBeEnabled();
  });

  it('picks another card', async () => {
    const { user, choices } = await openChoices();
    const aws = choices.getByRole('radio', { name: 'AWS' });
    await waitFor(() => {
      expect(aws).toBeEnabled();
    });
    await user.click(aws);
    expect(aws).toBeChecked();
    expect(choices.getByRole('radio', { name: 'A machine you control' })).not.toBeChecked();
  });

  it('offers DigitalOcean, AWS and Kubernetes on a computer with no stable address', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { choices } = await openChoices();
    const reason = 'Needs Wrapt on a server with its own address.';
    // Another cloud provider and the temporary runner say it (mockup `buAvail`: a temporary
    // runner made from this computer is not offered yet), and the old promise of more is gone.
    expect(await choices.findAllByText(reason)).toHaveLength(2);
    expect(choices.queryByText(/Coming soon/)).toBeNull();
    for (const title of ['Another cloud provider', 'A temporary cloud runner'])
      expect(choices.getByRole('radio', { name: title })).toBeDisabled();
    expect(choices.getAllByText('Not available')).toHaveLength(2);
    for (const title of ['DigitalOcean', 'AWS', 'A Kubernetes cluster'])
      expect(choices.getByRole('radio', { name: title })).toBeEnabled();
    expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeEnabled();
    expect(choices.getByRole('radio', { name: ADVANCED })).toBeEnabled();
  });

  it('says which setting the operator still has to set when this computer is not set up', async () => {
    mockRunners.cloudAvailability = 'no_address_not_set_up';
    const { choices } = await openChoices();
    expect(
      await choices.findByText(
        'Not set up on this computer: the operator still has to set aws_installer_url.',
      ),
    ).toBeVisible();
    expect(
      choices.getAllByText('Not set up on this computer: the operator still has to set seat_key.'),
    ).toHaveLength(2);
    // Another cloud provider and the temporary runner, which is not offered on this computer yet.
    expect(choices.getAllByText('Needs Wrapt on a server with its own address.')).toHaveLength(2);
    for (const title of [
      'DigitalOcean',
      'AWS',
      'Another cloud provider',
      'A Kubernetes cluster',
      'A temporary cloud runner',
    ])
      expect(choices.getByRole('radio', { name: title })).toBeDisabled();
    expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeEnabled();
  });

  it('disables the choices that are not set up on this server, and only those', async () => {
    mockRunners.cloudAvailability = 'not_set_up';
    const { choices } = await openChoices();
    // On the DigitalOcean card, and on the temporary runner card, which needs either provider.
    expect(
      await choices.findAllByText(
        'Not set up on this server: the server’s operator adds a DigitalOcean app.',
      ),
    ).toHaveLength(2);
    expect(choices.getByRole('radio', { name: 'A temporary cloud runner' })).toBeDisabled();
    expect(
      choices.getByText('Not set up on this server: the server’s operator adds an AWS template.'),
    ).toBeVisible();
    expect(
      choices.getByText('Not set up on this server: the server’s operator adds a runner image.'),
    ).toBeVisible();
    expect(choices.getByRole('radio', { name: 'DigitalOcean' })).toBeDisabled();
    expect(choices.getByRole('radio', { name: 'AWS' })).toBeDisabled();
    expect(choices.getByRole('radio', { name: 'A Kubernetes cluster' })).toBeDisabled();
    expect(choices.getByRole('radio', { name: 'Another cloud provider' })).toBeEnabled();
    expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeEnabled();
    expect(choices.getByRole('radio', { name: ADVANCED })).toBeEnabled();
  });

  it('keeps a machine you control and Advanced usable when the options cannot be read', async () => {
    server.use(
      http.get(`${SERVERS}/options`, () => problemBody(500, 'internal', { detail: 'Failed' })),
    );
    const { user, choices } = await openChoices();
    expect(choices.getByRole('radio', { name: 'A machine you control' })).toBeEnabled();
    expect(choices.getByRole('radio', { name: ADVANCED })).toBeEnabled();
    await waitFor(() => {
      expect(choices.getByRole('radio', { name: 'DigitalOcean' })).toBeDisabled();
    });
    await user.click(choices.getByRole('button', { name: 'Continue' }));
    expect(await choices.findByRole('button', { name: 'It shows a code' })).toBeVisible();
  });
});

describe('A machine you control', () => {
  it('shows the two tabs, and Back returns to the choices with it picked', async () => {
    const { user, choices } = await openChoices();
    await choose(user, choices, 'A machine you control');
    const dialog = await dialogOf('Add a machine');
    expect(await dialog.findByRole('button', { name: 'It shows a code' })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Set it up with a command' })).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Back' }));
    const again = await dialogOf('Add a machine');
    expect(await again.findByRole('radiogroup', { name: 'Where it runs' })).toBeVisible();
    expect(again.getByRole('radio', { name: 'A machine you control' })).toBeChecked();
    expect(again.queryByRole('button', { name: 'It shows a code' })).toBeNull();
  });
});

describe('Advanced', () => {
  it('opens the runner form titled Advanced, and Back returns with Advanced picked', async () => {
    const { user, choices } = await openChoices();
    await choose(user, choices, ADVANCED);
    const form = await dialogOf('Advanced');
    expect(
      form.getByText(
        'Your own Docker host or Kubernetes cluster. Created disabled. Enable it when it is ready.',
      ),
    ).toBeVisible();
    expect(form.getByLabelText('Name')).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Back' }));
    const again = await dialogOf('Add a machine');
    expect(await again.findByRole('radio', { name: ADVANCED })).toBeChecked();
  });

  it('creates a runner from it and opens its drawer', async () => {
    const { user, choices } = await openChoices();
    await choose(user, choices, ADVANCED);
    const form = await dialogOf('Advanced');
    await user.type(form.getByLabelText('Name'), 'box-9');
    await user.type(form.getByLabelText('Settings'), 'socket=/var/run/docker.sock');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    await waitFor(() => {
      expect(writes('/api/v1/admin/runners')).toHaveLength(1);
    });
    expect(await screen.findByText('box-9 is created, disabled')).toBeVisible();
    expect(await screen.findByRole('dialog', { name: 'box-9' })).toBeVisible();
  });
});

describe('DigitalOcean', () => {
  const openDo = async () => {
    const opened = await openChoice('DigitalOcean', 'DigitalOcean');
    // The regions come with the account's choices.
    await opened.form.findByRole('option', { name: 'New York 3 (nyc3)' });
    return opened;
  };
  const OWN = 'Your account: Maya Lind (maya@wrapt.example)';
  const ORG = 'Company account: Example Team (ops@example.com)';
  const create = (form: Dialog, user: User) =>
    user.click(form.getByRole('button', { name: 'Create server' }));
  const authorize = () => {
    return stubLocation('/admin/threads.runners', '');
  };

  it('lists the company’s account and the person’s own, and Connect DigitalOcean', async () => {
    const { form } = await openDo();
    const account = form.getByLabelText('Account');
    expect(
      within(account)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual([ORG, OWN, 'Connect DigitalOcean…']);
    expect(account).toHaveValue(ORG_CONNECTION_ID);
    expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'do-build-3');
    expect(
      form.getByText('Also the runner’s name. Lowercase letters, digits and dashes.'),
    ).toBeVisible();
    expect(form.getByRole('option', { name: 'Frankfurt 1 (fra1)' })).toBeVisible();
    const sizes = within(form.getByRole('listbox', { name: 'Size' }));
    expect(sizes.getAllByRole('option')).toHaveLength(3);
    expect(sizes.getByText('4 vCPUs · 8 GB memory · 160 GB disk')).toBeVisible();
    expect(sizes.getByText('$48 a month')).toBeVisible();
    expect(sizes.getByText('$0.071 an hour')).toBeVisible();
    expect(sizes.getByRole('option', { name: /s-4vcpu-8gb/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });

  it('connects the company’s account and goes to the sign-in address', async () => {
    const bodies: unknown[] = [];
    server.use(
      http.post('/api/v1/integrations/connections\\:connect', async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json(
          { authorize_url: 'https://auth.example/digitalocean' },
          { status: 202 },
        );
      }),
    );
    const assign = authorize();
    const { user, form } = await openDo();
    await user.selectOptions(form.getByLabelText('Account'), 'connect');
    expect(form.getByText('Every administrator can create servers with it.')).toBeVisible();
    expect(form.getByRole('button', { name: 'Create server' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await user.click(form.getByRole('button', { name: 'Connect DigitalOcean' }));
    await waitFor(() => {
      expect(assign).toHaveBeenCalledWith('https://auth.example/digitalocean');
    });
    expect(bodies).toEqual([
      { provider: 'digitalocean', scope_kind: 'org', return_to: '/admin/runners' },
    ]);
  });

  it('connects an account just for the person', async () => {
    const bodies: unknown[] = [];
    server.use(
      http.post('/api/v1/integrations/connections\\:connect', async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json(
          { authorize_url: 'https://auth.example/digitalocean' },
          { status: 202 },
        );
      }),
    );
    const assign = authorize();
    const { user, form } = await openDo();
    await user.selectOptions(form.getByLabelText('Account'), 'connect');
    await user.click(form.getByRole('button', { name: 'Just for me' }));
    expect(
      form.getByText(
        'Only you can use this account. Servers you create with it can be destroyed from Wrapt only by you.',
      ),
    ).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Connect DigitalOcean' }));
    await waitFor(() => {
      expect(assign).toHaveBeenCalledTimes(1);
    });
    expect(bodies).toEqual([
      { provider: 'digitalocean', scope_kind: 'user', return_to: '/admin/runners' },
    ]);
  });

  it('says the name rule and sends nothing for a name that does not fit', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'Bad Name');
    await create(form, user);
    expect(
      await form.findByText(
        'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
      ),
    ).toBeVisible();
    expect(writes(SERVERS)).toHaveLength(0);
  });

  it('creates the server, shows the steps, then the fingerprint with the DigitalOcean hint', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await create(form, user);
    await waitFor(() => {
      expect(writes(SERVERS)).toHaveLength(1);
    });
    expect(writes(SERVERS)[0]?.body).toEqual({
      provider: 'digitalocean',
      name: 'do-build-3',
      region: 'nyc3',
      size: 's-4vcpu-8gb',
      connection: ORG_CONNECTION_ID,
    });
    expect(writes(SERVERS)[0]?.idempotencyKey).toBeTruthy();
    const progress = await dialogOf('Creating do-build-3');
    expect(progress.getByText(ORG)).toBeVisible();
    const steps = progress.getAllByRole('listitem');
    expect(steps.map((s) => s.textContent.replace(/^[\d✓]+/, ''))).toEqual([
      'Creating the server',
      'Installing the runner (a few minutes)',
      'Waiting for it to pair',
    ]);
    // The first read of a created server moves it to creating: the second step is the current one.
    await waitFor(() => {
      expect(steps[1]).toHaveAttribute('aria-current', 'step');
    });
    expect(
      progress.getByText(
        'You can close this. The server keeps setting up, and the runner appears in the list as “Waiting for confirmation” once it pairs.',
      ),
    ).toBeVisible();
    expect(progress.getByText('Close', { selector: 'button' })).toBeVisible();
    expect(progress.queryByRole('button', { name: 'Create server' })).toBeNull();
  });

  it('goes to Check the fingerprint when the server’s machine has paired', async () => {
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
              profiles: ['do-build-3'],
              created_at: SERVER_CLOCK,
              pairing: { state: 'pending', fingerprint: SERVER_FINGERPRINT },
            }),
      ),
    );
    await create(form, user);
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('do-build-3 is paired but not enabled.')).toBeVisible();
    expect(step2.getByText('Docker')).toBeVisible();
    expect(
      paragraph(
        step2,
        'In DigitalOcean, open the droplet’s Console and run sudo wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
    expect(step2.queryByText(/On the machine, run/)).toBeNull();
    expect(step2.getByRole('button', { name: 'Confirm and enable' })).toBeVisible();
  });

  it('shows what the server says when it was not created, with Back', async () => {
    mockRunners.cloudError = 'failed';
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await create(form, user);
    const progress = await dialogOf('Creating do-build-3');
    expect(await progress.findByText('DigitalOcean did not create the server.')).toBeVisible();
    await user.click(progress.getByRole('button', { name: 'Back' }));
    expect(await dialogOf('DigitalOcean')).toBeDefined();
    expect(await screen.findByRole('button', { name: 'Create server' })).toBeVisible();
  });

  it('says when DigitalOcean does not offer the size in the region', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await user.click(form.getByRole('option', { name: /s-8vcpu-16gb/ }));
    await create(form, user);
    expect(
      await form.findByText('DigitalOcean does not offer this size in this region.'),
    ).toBeVisible();
    expect(
      form.getByText(/Choose another size or another region\. Nothing was created\./),
    ).toBeVisible();
    expect(form.queryByRole('button', { name: 'Reconnect DigitalOcean' })).toBeNull();
  });

  it('offers Reconnect DigitalOcean when the account needs connecting again', async () => {
    const bodies: unknown[] = [];
    server.use(
      http.post(SERVERS, () => problemBody(409, 'conflict', { reason: 'cloud_reauth_needed' })),
      http.post('/api/v1/integrations/connections/:id\\:connect', async ({ request, params }) => {
        bodies.push({ id: params['id'], ...((await request.json()) as object) });
        return HttpResponse.json({ authorize_url: 'https://auth.example/again' }, { status: 202 });
      }),
    );
    const assign = authorize();
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await create(form, user);
    expect(await form.findByText('DigitalOcean no longer accepts this account.')).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Reconnect DigitalOcean' }));
    await waitFor(() => {
      expect(assign).toHaveBeenCalledWith('https://auth.example/again');
    });
    expect(bodies).toEqual([{ id: ORG_CONNECTION_ID, return_to: '/admin/runners' }]);
  });

  it('says when there were too many requests', async () => {
    mockRunners.cloudError = 'rate_limited';
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await create(form, user);
    expect(await form.findByText('DigitalOcean says there were too many requests.')).toBeVisible();
  });

  it('says when the name is in use', async () => {
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'lab-docker');
    await create(form, user);
    expect(
      await form.findByText('A runner with that name exists. Choose another name.'),
    ).toBeVisible();
  });

  it('asks for a recent sign-in before it creates a server', async () => {
    mockState.stepUpRequired = true;
    const { user, form } = await openDo();
    await user.type(form.getByLabelText('Name'), 'do-build-3');
    await create(form, user);
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });

  it('goes back to the choices with DigitalOcean picked', async () => {
    const { user, form } = await openDo();
    await user.click(form.getByRole('button', { name: 'Back' }));
    const again = await dialogOf('Add a machine');
    expect(await again.findByRole('radio', { name: 'DigitalOcean' })).toBeChecked();
  });
});

describe('AWS', () => {
  const link = 'https://console.aws.example/cloudformation/home?region=eu-west-1';

  it('creates the server, opens AWS in a new tab and waits for the machine to pair', async () => {
    const opened = vi.spyOn(window, 'open').mockReturnValue(null);
    const { user, form } = await openChoice('AWS', 'AWS');
    expect(form.getByLabelText('Region')).toHaveValue('eu-west-1');
    expect(form.getByLabelText('Instance type')).toHaveValue('t3.large');
    expect(form.getByRole('option', { name: 't3.large · 2 vCPUs, 8 GiB memory' })).toBeVisible();
    expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'aws-ci-2');
    expect(form.getByText(/Wrapt never gets access to your AWS account\./)).toBeVisible();
    await user.type(form.getByLabelText('Name'), 'aws-ci-2');
    await user.click(form.getByRole('button', { name: 'Open AWS' }));
    await waitFor(() => {
      expect(opened).toHaveBeenCalledTimes(1);
    });
    expect(writes(SERVERS)[0]?.body).toEqual({
      provider: 'aws',
      name: 'aws-ci-2',
      region: 'eu-west-1',
      instance_type: 't3.large',
    });
    const [url, target, features] = opened.mock.calls[0] ?? [];
    expect(String(url)).toContain(link);
    expect(String(url)).toContain('stackName=wrapt-server-aws-ci-2');
    expect(target).toBe('_blank');
    expect(features).toBe('noopener,noreferrer');
    const waiting = await dialogOf('AWS');
    expect(await waiting.findByText('Waiting for it to pair')).toBeVisible();
    expect(waiting.getByText('aws-ci-2')).toBeVisible();
    expect(
      waiting.getByText('Waiting for the server to pair. The link works for 60 minutes.'),
    ).toBeVisible();
    expect(
      waiting.getByText('The AWS page is open in another tab. Create the stack there.'),
    ).toBeVisible();
    await user.click(waiting.getByRole('button', { name: 'Open AWS again' }));
    expect(opened).toHaveBeenCalledTimes(2);
    expect(opened.mock.calls[1]?.[0]).toBe(url);
    // Opening it again creates nothing more.
    expect(writes(SERVERS)).toHaveLength(1);
  });

  it('goes to Check the fingerprint with the AWS hint when the machine has paired', async () => {
    vi.spyOn(window, 'open').mockReturnValue(null);
    const { user, form } = await openChoice('AWS', 'AWS');
    await user.type(form.getByLabelText('Name'), 'aws-ci-2');
    addPending('aws-ci-2', '198.51.100.20');
    await user.click(form.getByRole('button', { name: 'Open AWS' }));
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('aws-ci-2 is paired but not enabled.')).toBeVisible();
    expect(
      paragraph(
        step2,
        'In AWS: the instance → Actions → Monitor and troubleshoot → Get system log and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
  });

  it('says the name rule and does not open AWS for a bad name', async () => {
    const opened = vi.spyOn(window, 'open').mockReturnValue(null);
    const { user, form } = await openChoice('AWS', 'AWS');
    await user.type(form.getByLabelText('Name'), '9 lives');
    await user.click(form.getByRole('button', { name: 'Open AWS' }));
    expect(
      await form.findByText(
        'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
      ),
    ).toBeVisible();
    expect(opened).not.toHaveBeenCalled();
    expect(writes(SERVERS)).toHaveLength(0);
  });
});

describe('Another cloud provider', () => {
  it('creates the setup block for the name, with Copy and where to paste it', async () => {
    const { user, form } = await openChoice('Another cloud provider', 'Another cloud provider');
    expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'hetzner-1');
    expect(form.queryByText(/#cloud-config/)).toBeNull();
    await user.type(form.getByLabelText('Name'), 'hetzner-1');
    await user.click(form.getByRole('button', { name: 'Create the setup block' }));
    expect(await form.findByText(/#cloud-config/)).toBeVisible();
    expect(writes('/api/v1/admin/runner-pairing-tokens')).toHaveLength(1);
    expect(writes('/api/v1/admin/runner-pairing-tokens')[0]?.body).toEqual({ name: 'hetzner-1' });
    expect(
      form.getByText(
        /Create a server at your provider and paste this block where it asks for startup data/,
      ),
    ).toBeVisible();
    expect(form.getByText('hetzner-1', { selector: '.font-mono' })).toBeVisible();
    expect(
      form.getByText(
        'This one-time token works once and expires in 60 minutes. It is shown only now.',
      ),
    ).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Copy cloud-init' }));
    expect(await form.findByText('Copied.')).toBeVisible();
    expect(await navigator.clipboard.readText()).toMatch(/#cloud-config/);
  });

  it('waits for the server to pair after I have pasted it, then checks the fingerprint', async () => {
    const { user, form } = await openChoice('Another cloud provider', 'Another cloud provider');
    await user.type(form.getByLabelText('Name'), 'hetzner-1');
    await user.click(form.getByRole('button', { name: 'Create the setup block' }));
    await form.findByText(/#cloud-config/);
    await user.click(form.getByRole('button', { name: 'I have pasted it' }));
    const waiting = await dialogOf('Another cloud provider');
    expect(
      await waiting.findByText(
        'Waiting for the server to pair. The setup block works once and expires in 60 minutes.',
      ),
    ).toBeVisible();
    expect(waiting.getByText('Waiting for it to pair')).toBeVisible();
    expect(waiting.queryByText(/#cloud-config/)).toBeNull();
  });

  it('shows the fingerprint with the server hint once the machine has paired', async () => {
    const { user, form } = await openChoice('Another cloud provider', 'Another cloud provider');
    await user.type(form.getByLabelText('Name'), 'hetzner-1');
    await user.click(form.getByRole('button', { name: 'Create the setup block' }));
    await form.findByText(/#cloud-config/);
    addPending('hetzner-1', '192.0.2.30');
    await user.click(form.getByRole('button', { name: 'I have pasted it' }));
    const step2 = await dialogOf('Check the fingerprint');
    await step2.findByText('hetzner-1 is paired but not enabled.');
    expect(
      paragraph(
        step2,
        'On the server, run sudo wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
  });

  it('goes back to the choices with it picked', async () => {
    const { user, form } = await openChoice('Another cloud provider', 'Another cloud provider');
    await user.click(form.getByRole('button', { name: 'Back' }));
    const again = await dialogOf('Add a machine');
    expect(await again.findByRole('radio', { name: 'Another cloud provider' })).toBeChecked();
  });
});

describe('A Kubernetes cluster', () => {
  const createHelm = async (user: User, form: Dialog) => {
    await user.type(form.getByLabelText('Name'), 'k8s-build');
    await user.click(form.getByRole('button', { name: 'Create the Helm command' }));
    await form.findByText(/helm install wrapt-runner-k8s-build/);
  };

  it('shows the Helm line without the token, and says where the token is', async () => {
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'k8s-build');
    expect(
      form.getByText('Also the runner’s name and the namespace: wrapt-runner-NAME.'),
    ).toBeVisible();
    await createHelm(user, form);
    expect(writes('/api/v1/admin/runner-pairing-tokens:helm')[0]?.body).toEqual({
      name: 'k8s-build',
    });
    expect(form.getByText(/--set-file pairingToken=wrapt-pairing-token/)).toBeVisible();
    expect(form.queryByText(/wrpt_pair_/)).toBeNull();
    expect(
      paragraph(
        form,
        'Run it in the folder with the token file wrapt-pairing-token, then delete the file. The token is not in the command.',
      ),
    ).toBeVisible();
    expect(form.getByText('The token works once and expires in 60 minutes.')).toBeVisible();
    expect(form.getByRole('button', { name: 'Copy helm' })).toBeVisible();
  });

  it('downloads the token as a file named wrapt-pairing-token', async () => {
    const made: Blob[] = [];
    const create = vi.fn((blob: Blob) => {
      made.push(blob);
      return 'blob:wrapt-token';
    });
    // jsdom has no blob URLs: the test adds the two functions to the real class.
    Object.assign(globalThis.URL, { createObjectURL: create, revokeObjectURL: vi.fn() });
    const downloads: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download);
    });
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    await user.click(form.getByRole('button', { name: 'Download the token file' }));
    expect(downloads).toEqual(['wrapt-pairing-token']);
    expect(made).toHaveLength(1);
    expect(await readBlob(made[0] as Blob)).toBe('wrpt_pair_Hm4Qz8TnVx2Lc7Ws');
  });

  it('waits for the cluster to pair after I have run it, and Close ends the dialog', async () => {
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    await user.click(form.getByRole('button', { name: 'I have run it' }));
    const waiting = await dialogOf('A Kubernetes cluster');
    expect(
      await waiting.findByText(
        'Waiting for the cluster to pair. The token works once and expires in 60 minutes.',
      ),
    ).toBeVisible();
    expect(waiting.getByText('Waiting for it to pair')).toBeVisible();
    await user.click(await waiting.findByText('Close', { selector: 'button' }));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('shows Kind Kubernetes and the kubectl hint on the fingerprint step', async () => {
    const { user, form } = await openChoice('A Kubernetes cluster', 'A Kubernetes cluster');
    await createHelm(user, form);
    addPending('k8s-build', 'a pod in the cluster');
    await user.click(form.getByRole('button', { name: 'I have run it' }));
    const step2 = await dialogOf('Check the fingerprint');
    expect(await step2.findByText('Kubernetes')).toBeVisible();
    expect(
      paragraph(
        step2,
        'kubectl -n wrapt-runner-k8s-build exec deploy/wrapt-runner -- wrapt-sandbox runner status and check it shows exactly this fingerprint.',
      ),
    ).toBeVisible();
    expect(step2.queryByText('Docker')).toBeNull();
  });
});

describe('the DigitalOcean sign-in return', () => {
  const returnTo = (search: string) => {
    stubLocation('/admin/runners', search);
    return vi.spyOn(window.history, 'replaceState');
  };

  beforeEach(() => {
    vi.spyOn(window.history, 'replaceState').mockImplementation(() => undefined);
  });

  it('opens Admin > Runners on the DigitalOcean form with the connected account chosen', async () => {
    const search = `?oauth=connected&provider=digitalocean&connection=${OWN_CONNECTION_ID}`;
    const replaced = returnTo(search);
    const { router } = await open(`/admin/runners${search}`);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/threads.runners');
    });
    const form = await dialogOf('DigitalOcean');
    await waitFor(() => {
      expect(form.getByLabelText('Account')).toHaveValue(OWN_CONNECTION_ID);
    });
    expect(screen.queryByText(/was not connected/)).toBeNull();
    // The parameters go from the address, without a reload.
    expect(replaced).toHaveBeenCalled();
    const url = String(replaced.mock.calls.at(-1)?.[2]);
    expect(url).not.toContain('oauth');
    expect(url).not.toContain('provider');
    expect(url).not.toContain('connection');
  });

  it('shows the failure in plain words when the sign-in failed', async () => {
    const search = '?oauth=failed&provider=digitalocean&reason=access_denied';
    const replaced = returnTo(search);
    await open(`/admin/runners${search}`);
    const form = await dialogOf('DigitalOcean');
    expect(
      await form.findByText(
        'DigitalOcean was not connected. Choose Connect DigitalOcean to try again.',
      ),
    ).toBeVisible();
    expect(replaced).toHaveBeenCalled();
    expect(String(replaced.mock.calls.at(-1)?.[2])).not.toContain('oauth');
  });

  it('keeps a temporary runner’s form, and creates with burst: true, after a connected sign-in', async () => {
    sessionStorage.setItem('wrapt.threads.burstReturn', String(Date.now()));
    const search = `?oauth=connected&provider=digitalocean&connection=${OWN_CONNECTION_ID}`;
    returnTo(search);
    const user = userEvent.setup();
    await open(`/admin/runners${search}`);
    const form = await dialogOf('Start a temporary runner');
    await waitFor(() => {
      expect(form.getByLabelText('Account')).toHaveValue(OWN_CONNECTION_ID);
    });
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await user.click(form.getByRole('button', { name: 'Create server' }));
    await waitFor(() => {
      expect(writes(SERVERS)).toHaveLength(1);
    });
    expect(writes(SERVERS)[0]?.body).toMatchObject({ burst: true, connection: OWN_CONNECTION_ID });
    // The note is read once.
    expect(sessionStorage.getItem('wrapt.threads.burstReturn')).toBeNull();
  });

  it('keeps a temporary runner’s form when the sign-in failed', async () => {
    sessionStorage.setItem('wrapt.threads.burstReturn', String(Date.now()));
    const search = '?oauth=failed&provider=digitalocean&reason=access_denied';
    returnTo(search);
    await open(`/admin/runners${search}`);
    const form = await dialogOf('Start a temporary runner');
    expect(
      await form.findByText(
        'DigitalOcean was not connected. Choose Connect DigitalOcean to try again.',
      ),
    ).toBeVisible();
  });

  it('ignores a note that is old, and a return that is not a temporary runner’s', async () => {
    sessionStorage.setItem('wrapt.threads.burstReturn', String(Date.now() - 31 * 60 * 1000));
    const search = `?oauth=connected&provider=digitalocean&connection=${OWN_CONNECTION_ID}`;
    returnTo(search);
    await open(`/admin/runners${search}`);
    expect(await dialogOf('DigitalOcean')).toBeDefined();
    expect(screen.queryByRole('dialog', { name: 'Start a temporary runner' })).toBeNull();
  });

  it('notes a temporary runner before Connect DigitalOcean leaves the page', async () => {
    server.use(
      http.post('/api/v1/integrations/connections\\:connect', () =>
        HttpResponse.json({ authorize_url: 'https://auth.example/digitalocean' }, { status: 202 }),
      ),
    );
    stubLocation('/admin/threads.runners', '');
    const user = userEvent.setup();
    await open(PAGE);
    await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
    const choices = await dialogOf('Add a machine');
    const card = choices.getByRole('radio', { name: 'A temporary cloud runner' });
    await waitFor(() => {
      expect(card).toBeEnabled();
    });
    await user.click(card);
    await user.click(choices.getByRole('button', { name: 'Continue' }));
    await user.click(
      (await dialogOf('Start a temporary runner')).getByRole('button', { name: 'Continue' }),
    );
    const form = await dialogOf('Start a temporary runner');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    await user.selectOptions(form.getByLabelText('Account'), 'connect');
    await user.click(form.getByRole('button', { name: 'Connect DigitalOcean' }));
    await waitFor(() => {
      expect(sessionStorage.getItem('wrapt.threads.burstReturn')).not.toBeNull();
    });
  });

  it('does not open anything for another provider', async () => {
    const search =
      '?oauth=connected&provider=github&connection=019b0000-0000-7000-8000-0000000000c2';
    returnTo(search);
    await open(`/admin/runners${search}`);
    expect(await screen.findByRole('button', { name: 'Add a machine' })).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'DigitalOcean' })).toBeNull();
  });
});
