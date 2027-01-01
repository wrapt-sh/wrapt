import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { currentDefault, mockRunners, seedRunnerStates } from '@/mocks/runners';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Admin > Runners (OS4b-2, ADR-0117 section 5; mockup `runnersBody`, `drawerRunner`,
 * `MODALS.runner`): the table with the default marker, the override count and the egress badge,
 * the drawer, enable with the acknowledgement, disable, the defaults, New runner and the plain
 * words of each refusal.
 */
setupThreadsWorld();
afterEach(() => {
  vi.useRealTimers();
  server.resetHandlers();
});

const URL = '/admin/threads.runners';
const lastWrite = () => mockRunners.writes.at(-1);
const runner = (name: string) => {
  const found = mockRunners.runners.find((r) => r.name === name);
  if (!found) throw new Error(name);
  return found;
};
const rowOf = async (name: string) => {
  const row = await screen.findByRole('row', { name: `Open ${name}` });
  return { row, ...within(row) };
};
const openDrawer = async (name: string) => {
  const user = userEvent.setup();
  await user.click((await rowOf(name)).row);
  return { user, drawer: within(await screen.findByRole('dialog', { name })) };
};
// New runner is the Advanced choice of Add a machine.
const openAdvanced = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
  const choices = within(await screen.findByRole('dialog', { name: 'Add a machine' }));
  await user.click(choices.getByRole('radio', { name: /^Advanced/ }));
  await user.click(choices.getByRole('button', { name: 'Continue' }));
};
const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

const clockTime = (iso: string): string => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};

describe('health (OV4a)', () => {
  it('shows Online, and Offline with the time it was last seen', async () => {
    await open(URL);
    const def = await rowOf('default');
    expect(def.getByText('Online')).toBeVisible();
    // The slots beside the pill; an online runner has no last seen line (mockup `rnStateSub`).
    expect(def.getByText('2/4')).toBeVisible();
    expect(def.queryByText(/Last seen/)).toBeNull();
    const staging = await rowOf('k8s-staging');
    expect(staging.getByText('Offline')).toBeVisible();
    expect(staging.getByText(`Last seen ${clockTime('2026-12-01T14:05:00.000Z')}`)).toBeVisible();
  });

  it('follows a runner that restarts while the screen is open', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    await open(URL);
    const row = await rowOf('default');
    expect(await row.findByText('Online')).toBeVisible();

    const restarted = runner('default');
    restarted.health = 'offline';
    restarted.starting_until = new Date(Date.now() + 80_000).toISOString();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(await row.findByText('Starting, about 2 min')).toBeVisible();
    expect(row.queryByText('Online')).toBeNull();

    restarted.health = 'online';
    restarted.starting_until = null;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(await row.findByText('Online')).toBeVisible();
  });

  it('says Never connected, with no last seen line', async () => {
    const staging = runner('k8s-staging');
    staging.health = 'never_seen';
    staging.last_seen = null;
    await open(URL);
    const row = await rowOf('k8s-staging');
    expect(row.getByText('Never connected')).toBeVisible();
    expect(row.queryByText(/Last seen/)).toBeNull();
  });

  it('shows a disabled runner as Disabled only', async () => {
    await open(URL);
    const row = await rowOf('lab-docker');
    expect(row.getAllByText('Disabled')).toHaveLength(1);
    expect(row.queryByText('Online')).toBeNull();
    expect(row.queryByText('Offline')).toBeNull();
  });

  it('lists health, last seen and the running count in the drawer', async () => {
    await open(URL);
    const { drawer } = await openDrawer('default');
    expect(await drawer.findByText('State')).toBeVisible();
    expect(drawer.getAllByText('Online').length).toBeGreaterThan(0);
    expect(drawer.getByText('Last seen')).toBeVisible();
    expect(drawer.getAllByText('2/4').length).toBeGreaterThan(0);
  });
});

describe('the table', () => {
  it('lists the runners with the mockup columns', async () => {
    await open(URL);
    const table = await screen.findByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual([
      'Runner',
      'Kind',
      'Status',
      'Overrides',
      'Isolation',
      'Persistence',
      'Snapshots',
      'Docker',
      'Egress',
    ]);
    expect(screen.getByRole('heading', { name: 'Runners' })).toBeVisible();
    expect(
      await screen.findByText("10 enabled of 13 · where a thread's sandbox runs"),
    ).toBeVisible();
    expect(screen.getByRole('button', { name: 'Add a machine' })).toBeVisible();
    expect(
      screen.getByText(
        /A thread keeps the runner it started on\. Draining a runner stops new starts while its threads finish/,
      ),
    ).toBeVisible();
  });

  it('marks the default and the announced runner, and says who shares a backend', async () => {
    await open(URL);
    const def = await rowOf('default');
    expect(def.getByText('Default')).toBeVisible();
    expect(def.getByText('Announced')).toBeVisible();
    expect(def.getByText('Shared backend')).toBeVisible();
    expect(def.getByText('Docker')).toBeVisible();
    expect(def.getByText('vm')).toBeVisible();
    expect(def.getByText('volume')).toBeVisible();
    expect(def.getByText('Yes')).toBeVisible();
    expect(def.getByText('privileged-vm')).toBeVisible();
    expect(def.getByText('Open')).toBeVisible();
    const prod = await rowOf('k8s-prod');
    expect(prod.queryByText('Default')).toBeNull();
    expect(prod.getByText('Isolated per thread')).toBeVisible();
    expect(prod.getByText('Kubernetes')).toBeVisible();
  });

  it('shows the override count, the egress badge and a runner without capabilities', async () => {
    await open(URL);
    const prod = await rowOf('k8s-prod');
    expect(prod.getByText('2')).toBeVisible();
    expect(prod.getByText('projects')).toBeVisible();
    expect(prod.getByText('Provider allowlist')).toBeVisible();
    const staging = await rowOf('k8s-staging');
    expect(staging.getByText('1')).toBeVisible();
    expect(staging.getByText('project')).toBeVisible();
    expect(staging.getByText('Proxy')).toBeVisible();
    expect(staging.getByText('No')).toBeVisible();
    const lab = await rowOf('lab-docker');
    expect(lab.getByText('Disabled')).toBeVisible();
    expect(lab.getByText('Open')).toBeVisible();
    // Nothing announced: dashes for the capabilities and no overrides.
    expect(lab.getAllByText('–').length).toBeGreaterThanOrEqual(5);
  });

  it('warns when no runner is the default', async () => {
    mockRunners.instanceDefault = null;
    await open(URL);
    const alert = (await screen.findByText('No default runner.')).closest('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(alert).toHaveTextContent('No default runner.');
    expect(alert).toHaveTextContent('Threads cannot start until you choose one.');
  });

  it('flags an enabled shared runner nobody acknowledged', async () => {
    runner('lab-docker').enabled = true;
    await open(URL);
    expect((await rowOf('lab-docker')).getByText('Needs acknowledgement')).toBeVisible();
  });
});

describe('the drawer', () => {
  it('shows the summary, the acknowledgement, the capabilities and the defaults of an announced runner', async () => {
    await open(URL);
    const { drawer } = await openDrawer('default');
    expect(drawer.getByText('Docker runner · announced by the control plane')).toBeVisible();
    expect(drawer.getByText('Everyone')).toBeVisible();
    expect(drawer.getByText('docker:daemon-6f2a91')).toBeVisible();
    expect(drawer.getByText('Share the backend')).toBeVisible();
    expect(await drawer.findByText('Maya Lind')).toBeVisible();
    expect(
      drawer.getByText(
        /Threads of different people share this backend.*If Wrapt itself runs on this machine.*also reaches Wrapt’s data and keys\./,
      ),
    ).toBeVisible();
    expect(drawer.getByText('Shared-backend risk')).toBeVisible();
    expect(drawer.getByText('Yes (copy)')).toBeVisible();
    expect(drawer.getByText('Docker in thread')).toBeVisible();
    expect(drawer.getByText('No settings. The control plane supplies them.')).toBeVisible();
    expect(drawer.getByText('(this runner)')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Clear' })).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeVisible();
    expect(drawer.queryByRole('checkbox')).toBeNull();
  });

  it('shows the configuration and the secret references, never a value', async () => {
    await open(URL);
    const { drawer } = await openDrawer('k8s-prod');
    expect(drawer.getByText('fast-ssd')).toBeVisible();
    expect(drawer.getByText('file:k8s-prod.kubeconfig')).toBeVisible();
    expect(
      drawer.getByText(
        'References only. The control plane reads the value itself, from its own environment or files.',
      ),
    ).toBeVisible();
    expect(drawer.getByText('2 projects use it as their default')).toBeVisible();
    expect(drawer.queryByText('Shared-backend risk')).toBeNull();
    expect(drawer.getByText('Threads')).toBeVisible();
    expect(drawer.getByText('Isolated per thread')).toBeVisible();
  });

  it('says who may start threads on a runner, and the longest session', async () => {
    await open(URL);
    const staging = await openDrawer('k8s-staging');
    expect(staging.drawer.getByText('3 people')).toBeVisible();
    expect(staging.drawer.getByText('12 hours')).toBeVisible();
    expect(staging.drawer.getByText('1 project uses it as their default')).toBeVisible();
    await staging.user.click(staging.drawer.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const lab = await openDrawer('lab-docker');
    expect(lab.drawer.getByText('Administrators only')).toBeVisible();
    expect(lab.drawer.getByText('Not announced yet')).toBeVisible();
    expect(lab.drawer.getByText('lab-docker-host')).toBeVisible();
    expect(lab.drawer.getByText('No project uses it as their default')).toBeVisible();
  });
});

describe('Enable and Disable', () => {
  it('asks for the acknowledgement of a shared runner before it enables', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    expect(drawer.getByRole('checkbox', { name: /I understand the risk/ })).not.toBeChecked();
    expect(drawer.getByText(/also reaches Wrapt’s data and keys\./)).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Enable' })).toHaveAttribute('aria-disabled', 'true');
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    expect(await drawer.findByText('Acknowledge the risk first')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('enables a shared runner with acknowledge: true once the box is checked', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(drawer.getByRole('checkbox', { name: /I understand the risk/ }));
    expect(drawer.getByRole('button', { name: 'Enable' })).not.toHaveAttribute('aria-disabled');
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/admin/runners/lab-docker:enable',
        body: { acknowledge: true },
      });
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(await screen.findByText('lab-docker is enabled')).toBeVisible();
    expect(await drawer.findByRole('button', { name: 'Disable' })).toBeVisible();
    expect(await drawer.findByText('Maya Lind')).toBeVisible();
    expect(runner('lab-docker').enabled).toBe(true);
  });

  it('sends no acknowledgement for a runner that does not need one', async () => {
    runner('k8s-prod').enabled = false;
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/admin/runners/k8s-prod:enable',
        body: {},
      });
    });
    expect(await screen.findByText('k8s-prod is enabled')).toBeVisible();
  });

  it('disables a runner and says running sandboxes keep being served', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/admin/runners/k8s-prod:disable' });
    });
    expect(
      await screen.findByText('k8s-prod is disabled. Running sandboxes keep being served.'),
    ).toBeVisible();
    expect(await drawer.findByRole('button', { name: 'Enable' })).toBeVisible();
  });

  it('asks for a recent sign-in when enabling a shared runner', async () => {
    mockState.stepUpRequired = true;
    const { router } = await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(drawer.getByRole('checkbox', { name: /I understand the risk/ }));
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    expect(await drawer.findByText("Confirm it's you")).toBeVisible();
    expect(drawer.getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent(router.state.location.href)}`,
    );
    expect(runner('lab-docker').enabled).toBe(false);
  });

  it('words the refusal of a missing acknowledgement', async () => {
    server.use(
      http.post('/api/v1/admin/runners/:name\\:enable', () =>
        problemBody(409, 'conflict', { reason: 'acknowledgement_required' }),
      ),
    );
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(drawer.getByRole('checkbox', { name: /I understand the risk/ }));
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    expect(
      await drawer.findByText(/Acknowledge that threads of different people share this backend/),
    ).toBeVisible();
  });

  it('words a changed backend identity', async () => {
    server.use(
      http.post('/api/v1/admin/runners/:name\\:disable', () =>
        problemBody(409, 'conflict', { reason: 'runner_identity_changed' }),
      ),
    );
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    expect(
      await drawer.findByText(/another backend while a sandbox still runs on it/),
    ).toBeVisible();
  });

  it('words a runner the person may not use', async () => {
    server.use(
      http.post('/api/v1/admin/runners\\:setDefault', () =>
        problemBody(403, 'forbidden', { reason: 'runner_not_allowed' }),
      ),
    );
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Make default' }));
    expect(
      await drawer.findByText('This person may not start threads on that runner.'),
    ).toBeVisible();
  });

  it('refetches and says to try again after a version conflict', async () => {
    server.use(
      http.post('/api/v1/admin/runners/:name\\:disable', () =>
        problemBody(412, 'version_conflict'),
      ),
    );
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    expect(await drawer.findByText('This runner changed; try again')).toBeVisible();
  });
});

describe('Defaults', () => {
  it('makes an enabled runner the default', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Make default' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/admin/runners:setDefault',
        body: { name: 'k8s-prod' },
      });
    });
    expect(await screen.findByText('k8s-prod is the default runner')).toBeVisible();
    expect(await drawer.findByRole('button', { name: 'Clear' })).toBeVisible();
    expect(mockRunners.instanceDefault).toBe('k8s-prod');
  });

  it('clears the default and says threads cannot start', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('default');
    await user.click(drawer.getByRole('button', { name: 'Clear' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/admin/runners:setDefault',
        body: { name: null },
      });
    });
    expect(
      await screen.findByText('No default runner. Threads cannot start until one is chosen.'),
    ).toBeVisible();
    expect(mockRunners.instanceDefault).toBeNull();
  });

  it('cannot make a disabled runner the default or use it for a project', async () => {
    await open(URL);
    const { drawer } = await openDrawer('lab-docker');
    expect(drawer.getByRole('button', { name: 'Make default' })).toBeDisabled();
    expect(drawer.getByRole('button', { name: 'Use for project' })).toBeDisabled();
  });

  it('asks for a recent sign-in to change the default', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Make default' }));
    expect(await drawer.findByText("Confirm it's you")).toBeVisible();
    expect(currentDefault()).toBe('default');
  });

  it('uses a runner for a project, naming the project, and counts it', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    const picker = drawer.getByRole('combobox', { name: 'Project' });
    expect(await within(picker).findByRole('option', { name: 'Default' })).toBeVisible();
    await user.click(drawer.getByRole('button', { name: 'Use for project' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/admin/runners:setProjectDefault',
        body: { project: 'default', name: 'k8s-prod' },
      });
    });
    expect(await screen.findByText('Default uses k8s-prod by default')).toBeVisible();
    expect(await drawer.findByText('3 projects use it as their default')).toBeVisible();
  });
});

describe('New runner', () => {
  const dialogOf = async () => within(await screen.findByRole('dialog', { name: 'Advanced' }));

  it('creates a Kubernetes runner disabled and opens it', async () => {
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    expect(
      form.getByText(
        'Your own Docker host or Kubernetes cluster. Created disabled. Enable it when it is ready.',
      ),
    ).toBeVisible();
    expect(
      form.getByText(
        'A name, never the value: env:NAME, file:NAME or store:NAME (set its value in the runner’s Secrets).',
      ),
    ).toBeVisible();
    await user.type(form.getByLabelText('Name'), 'k8s-eu');
    await user.selectOptions(form.getByLabelText('Kind'), 'k8s');
    await user.type(form.getByLabelText('Settings'), 'image_stable=registry.example/threads:1');
    await user.type(form.getByLabelText('Secret reference'), 'file:k8s-eu.kubeconfig');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/admin/runners',
        body: {
          name: 'k8s-eu',
          kind: 'k8s',
          config: { image_stable: 'registry.example/threads:1' },
          secret_refs: { kubeconfig: 'file:k8s-eu.kubeconfig' },
        },
      });
    });
    expect(await screen.findByText('k8s-eu is created, disabled')).toBeVisible();
    const drawer = within(await screen.findByRole('dialog', { name: 'k8s-eu' }));
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeVisible();
    expect(drawer.getByText('file:k8s-eu.kubeconfig')).toBeVisible();
  });

  it('creates a Docker runner without a reference', async () => {
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    await user.type(form.getByLabelText('Name'), 'box-1');
    await user.type(form.getByLabelText('Settings'), 'socket=/var/run/docker.sock');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ body: { name: 'box-1', kind: 'docker' } });
    });
    expect(lastWrite()?.body).not.toHaveProperty('secret_refs');
  });

  it('says what a bad name or a secret value should look like, and sends nothing', async () => {
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    await user.type(form.getByLabelText('Name'), 'Bad Name');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(
      await form.findByText(
        'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
      ),
    ).toBeVisible();
    await user.clear(form.getByLabelText('Name'));
    await user.type(form.getByLabelText('Name'), 'box-2');
    await user.type(form.getByLabelText('Secret reference'), 'tcp://user:pass@host.example');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(
      await form.findByText(
        'Give a reference name such as env:NAME, file:NAME or store:NAME, not a secret value.',
      ),
    ).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('shows the server refusal of a name that exists', async () => {
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    await user.type(form.getByLabelText('Name'), 'lab-docker');
    await user.type(form.getByLabelText('Settings'), 'socket=/var/run/docker.sock');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(await form.findByText('A runner with that name exists.')).toBeVisible();
    expect(mockRunners.runners.filter((r) => r.name === 'lab-docker')).toHaveLength(1);
  });

  it('puts a server field error under the field', async () => {
    server.use(
      http.post('/api/v1/admin/runners', () =>
        problemBody(422, 'validation_failed', {
          errors: [
            { pointer: '/secret_refs/host', code: 'invalid', message: 'No such reference.' },
          ],
        }),
      ),
    );
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    await user.type(form.getByLabelText('Name'), 'box-3');
    await user.type(form.getByLabelText('Secret reference'), 'env:BOX_3');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(await form.findByText('No such reference.')).toBeVisible();
  });
});

describe('Edit runner', () => {
  const editOf = async (name: string) => {
    const { user, drawer } = await openDrawer(name);
    await user.click(drawer.getByRole('button', { name: 'Edit' }));
    return { user, form: within(await screen.findByRole('dialog', { name: `Edit ${name}` })) };
  };

  it('saves only what changed, with If-Match', async () => {
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    expect(form.getByLabelText('Settings')).toHaveValue(
      'context=prod\nnamespace=wrapt-threads\nstorage_class=fast-ssd\nimage_stable=registry.example/threads:1.4',
    );
    await user.selectOptions(form.getByLabelText('Allowed for'), 'admins');
    await user.click(form.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'PATCH',
        path: '/api/v1/admin/runners/k8s-prod',
        ifMatch: '"5"',
        body: { allowed_for: { mode: 'admins' } },
      });
    });
    expect(lastWrite()?.body).not.toHaveProperty('config');
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(await screen.findByText('k8s-prod is saved')).toBeVisible();
    expect(runner('k8s-prod').allowed_for.mode).toBe('admins');
  });

  it('removes a setting by deleting its line', async () => {
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    await user.clear(form.getByLabelText('Settings'));
    await user.type(form.getByLabelText('Settings'), 'context=prod{enter}namespace=wrapt-threads');
    await user.click(form.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ body: { config: { storage_class: null } } });
    });
  });

  it('refuses a secret value and a line that is not key=value, sending nothing', async () => {
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    const writes = mockRunners.writes.length;
    await user.clear(form.getByLabelText('Secret reference'));
    await user.type(form.getByLabelText('Secret reference'), 'sk-live-123');
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(
      await form.findByText(
        'Give a reference name such as env:NAME, file:NAME or store:NAME, not a secret value.',
      ),
    ).toBeVisible();
    await user.clear(form.getByLabelText('Secret reference'));
    await user.type(form.getByLabelText('Secret reference'), 'file:k8s-prod.kubeconfig');
    await user.type(form.getByLabelText('Settings'), '{enter}oops');
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(await form.findByText('“oops” is not key=value.')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(writes);
  });

  it('words a change of backend while a sandbox runs on the runner', async () => {
    await open(URL);
    const { user, form } = await editOf('default');
    await user.type(form.getByLabelText('Settings'), 'context=other');
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(await form.findByText(/another backend while a sandbox still runs on it/)).toBeVisible();
  });

  it('says to try again after a version conflict and refetches', async () => {
    server.use(
      http.patch('/api/v1/admin/runners/:name', () => problemBody(412, 'version_conflict')),
    );
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    await user.selectOptions(form.getByLabelText('Allowed for'), 'admins');
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(
      await form.findByText('This runner changed; reload it to see the new values'),
    ).toBeVisible();
  });
});

describe('a disabled default', () => {
  it('stays the default and the table warns that threads cannot start', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Make default' }));
    await screen.findByText('k8s-prod is the default runner');
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    expect(await screen.findByText('The default runner is disabled.')).toBeVisible();
    expect(currentDefault()).toBe('k8s-prod');
  });
});

describe('New runner: what a kind needs', () => {
  const dialogOf = async () => within(await screen.findByRole('dialog', { name: 'Advanced' }));

  it('asks a Kubernetes runner for image_stable and a Docker one for a host, sending nothing', async () => {
    await open(URL);
    const user = userEvent.setup();
    await openAdvanced(user);
    const form = await dialogOf();
    const writes = mockRunners.writes.length;
    await user.type(form.getByLabelText('Name'), 'box-2');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(
      await form.findByText('A Docker runner needs a host or socket setting, or a host reference.'),
    ).toBeVisible();
    await user.selectOptions(form.getByLabelText('Kind'), 'k8s');
    await user.click(form.getByRole('button', { name: 'Create runner' }));
    expect(await form.findByText('A Kubernetes runner needs image_stable.')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(writes);
  });
});

describe('Edit runner: types, references and conflicts', () => {
  const editOf = async (name: string) => {
    const { user, drawer } = await openDrawer(name);
    await user.click(drawer.getByRole('button', { name: 'Edit' }));
    return { user, form: within(await screen.findByRole('dialog', { name: `Edit ${name}` })) };
  };

  it('sends a count as a number', async () => {
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    await user.type(form.getByLabelText('Settings'), '{enter}max_running=8');
    await user.click(form.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ body: { config: { max_running: 8 } } });
    });
  });

  it('keeps a nested file reference when only another field changes', async () => {
    runner('k8s-prod').secret_refs = { kubeconfig: 'file:clusters/prod.kubeconfig' };
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    await user.selectOptions(form.getByLabelText('Allowed for'), 'admins');
    await user.click(form.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ body: { allowed_for: { mode: 'admins' } } });
    });
    expect(lastWrite()?.body).not.toHaveProperty('secret_refs');
  });

  it('after a conflict offers Reload, and the next save uses the new version', async () => {
    await open(URL);
    const { user, form } = await editOf('k8s-prod');
    await user.selectOptions(form.getByLabelText('Allowed for'), 'admins');
    // Another administrator saved meanwhile.
    runner('k8s-prod').version = 6;
    runner('k8s-prod').config = { ...runner('k8s-prod').config, zone: 'eu' };
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(
      await form.findByText('This runner changed; reload it to see the new values'),
    ).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Reload' }));
    await waitFor(() => {
      expect(form.getByLabelText<HTMLTextAreaElement>('Settings').value).toContain('zone=eu');
    });
    await user.selectOptions(form.getByLabelText('Allowed for'), 'admins');
    await user.click(form.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        ifMatch: '"6"',
        body: { allowed_for: { mode: 'admins' } },
      });
    });
    expect(runner('k8s-prod').config).toHaveProperty('zone', 'eu');
  });
});

/*
 * OV4e (plan D1, D5, D8; mockup `rnStatePill`, `drawerRunner`, `MODALS.runnerdrain`,
 * `MODALS.runnerunpair`): the seven state words, Draining, the Drain and Unpair dialogs with what
 * still points at the runner, the refusals in plain words, unpaired runners last and read-only,
 * and Retry sign-out.
 */
describe('state pills (OV4e)', () => {
  it('shows every state with its word, the slots and the small line under the pill', async () => {
    seedRunnerStates();
    await open(URL);
    const def = await rowOf('default');
    expect(def.getByText('Online')).toBeVisible();
    expect(def.getByText('2/4')).toBeVisible();
    const full = await rowOf('build-box');
    expect(full.getByText('Full')).toBeVisible();
    expect(full.getByText('2/2')).toBeVisible();
    const draining = await rowOf('mac-mini');
    expect(draining.getByText('Draining')).toBeVisible();
    expect(
      draining.getByText(`Since ${clockTime('2026-12-02T14:02:00.000Z')} · 1 running`),
    ).toBeVisible();
    const never = await rowOf('edge-arm');
    expect(never.getByText('Never connected')).toBeVisible();
    expect((await rowOf('lab-docker')).getByText('Disabled')).toBeVisible();
    const offline = await rowOf('k8s-staging');
    expect(offline.getByText('Offline')).toBeVisible();
    const retired = await rowOf('old-lab');
    expect(retired.getByText('Unpaired')).toBeVisible();
    expect(retired.getByText(/^On [A-Z][a-z]{2} \d+$/)).toBeVisible();
  });

  it('no longer shows an Enabled pill', async () => {
    await open(URL);
    expect((await rowOf('default')).queryByText('Enabled')).toBeNull();
  });

  it('lists unpaired runners last, and counts only the live ones in the heading', async () => {
    seedRunnerStates();
    // The server may list it anywhere; the screen puts it last.
    const old = runner('old-lab');
    mockRunners.runners.splice(mockRunners.runners.indexOf(old), 1);
    mockRunners.runners.unshift(old);
    await open(URL);
    const rows = await screen.findAllByRole('row', { name: /^Open / });
    // Both unpaired runners (old-lab and the retired cloud runner do-old-1) go last, in list order.
    expect(rows.slice(-2).map((r) => r.getAttribute('aria-label'))).toEqual([
      'Open old-lab',
      'Open do-old-1',
    ]);
    // Seventeen runners, two unpaired (old-lab and do-old-1): fifteen live, twelve enabled
    // (lab-docker and the two machines waiting for confirmation, attic-server and build-docker,
    // are off).
    expect(
      await screen.findByText("12 enabled of 15 · where a thread's sandbox runs"),
    ).toBeVisible();
  });

  it('warns when the default was unpaired', async () => {
    seedRunnerStates();
    mockRunners.instanceDefault = 'old-lab';
    await open(URL);
    const unpaired = (await screen.findByText('The default runner was unpaired.')).closest(
      '[role="alert"]',
    );
    expect(unpaired).toHaveTextContent('Threads cannot start until you choose another default.');
  });

  it('warns when the default is draining', async () => {
    seedRunnerStates();
    mockRunners.instanceDefault = 'mac-mini';
    await open(URL);
    const alert = (await screen.findByText('The default runner is draining.')).closest(
      '[role="alert"]',
    );
    expect(alert).toHaveTextContent('stop draining it or choose another default');
  });
});

describe('Draining (OV4e)', () => {
  it('says since when and how many threads run, in the drawer', async () => {
    seedRunnerStates();
    await open(URL);
    const { drawer } = await openDrawer('mac-mini');
    expect(
      await drawer.findByText(
        `Draining since ${clockTime('2026-12-02T14:02:00.000Z')} · 1 running.`,
      ),
    ).toBeVisible();
    expect(drawer.getByText(/New threads cannot choose it; running threads finish/)).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Stop draining' })).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Drain' })).toBeNull();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeVisible();
  });

  it('says nothing runs on it when the count is zero', async () => {
    seedRunnerStates();
    runner('mac-mini').running = 0;
    await open(URL);
    const { drawer } = await openDrawer('mac-mini');
    expect(
      await drawer.findByText('Nothing runs on it now. You can unpair or disable it.'),
    ).toBeVisible();
  });

  it('asks before draining, says what it does, and sends :drain', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Drain' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Drain k8s-prod?' }));
    expect(dialog.getByText(/New threads cannot choose it/)).toBeVisible();
    expect(dialog.getByText('1 running')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
    await user.click(dialog.getByRole('button', { name: 'Drain runner' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/admin/runners/k8s-prod:drain',
      });
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(
      await screen.findByText('k8s-prod is draining. New threads cannot choose it.'),
    ).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Drain k8s-prod?' })).toBeNull();
    });
    expect(await drawer.findByRole('button', { name: 'Stop draining' })).toBeVisible();
    expect(runner('k8s-prod').draining_since).not.toBeNull();
  });

  it('sends nothing when the drain dialog is cancelled', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Drain' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Drain k8s-prod?' }));
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('ends draining with :enable ("Stop draining")', async () => {
    seedRunnerStates();
    await open(URL);
    const { user, drawer } = await openDrawer('mac-mini');
    await user.click(drawer.getByRole('button', { name: 'Stop draining' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        path: '/api/v1/admin/runners/mac-mini:enable',
        body: {},
      });
    });
    expect(await screen.findByText('mac-mini takes new threads again')).toBeVisible();
    expect(await drawer.findByRole('button', { name: 'Drain' })).toBeVisible();
    expect(runner('mac-mini').draining_since).toBeNull();
  });

  it('asks for a recent sign-in to drain', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Drain' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Drain k8s-prod?' }));
    await user.click(dialog.getByRole('button', { name: 'Drain runner' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
    expect(runner('k8s-prod').draining_since).toBeNull();
  });

  it('words the refusal for a runner that is not enabled', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(drawer.getByRole('button', { name: 'Drain' }));
    server.use(
      http.post('/api/v1/admin/runners/:name\\:drain', () =>
        problemBody(409, 'conflict', { reason: 'runner_not_enabled' }),
      ),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Drain k8s-prod?' }));
    await user.click(dialog.getByRole('button', { name: 'Drain runner' }));
    expect(
      await dialog.findByText('Only an enabled runner can drain. Enable it first.'),
    ).toBeVisible();
  });
});

describe('Unpair (OV4e)', () => {
  const unpairDialog = async () => within(await screen.findByRole('dialog', { name: /^Unpair / }));

  it('names what still points at the runner before it asks', async () => {
    mockRunners.instanceDefault = 'k8s-staging';
    mockRunners.projectDefaults.set('default', 'k8s-staging');
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-staging');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    expect(dialog.getByText('What still points at it')).toBeVisible();
    expect(dialog.getByText('It is the instance default.')).toBeVisible();
    expect(dialog.getByText('2 project defaults name it.')).toBeVisible();
    expect(dialog.getByText(/They stay set and refuse new threads/)).toBeVisible();
    expect(dialog.getByText(/This cannot be undone/)).toBeVisible();
  });

  it('says nothing points at an idle runner that is no default', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    expect(dialog.getByText(/Nothing points at it/)).toBeVisible();
    expect(
      dialog.getByText(/Suspended threads that were running on it cannot resume/),
    ).toBeVisible();
  });

  it('unpairs an idle runner with :unpair and shows it read-only', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    await user.click(dialog.getByRole('button', { name: 'Unpair runner' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/admin/runners/lab-docker:unpair',
      });
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(await screen.findByText('lab-docker is unpaired')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Unpair / })).toBeNull();
    });
    expect(
      await drawer.findByText(/Threads cannot use it and it cannot be turned on again/),
    ).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Enable' })).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Unpair' })).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Edit' })).toBeNull();
    expect(runner('lab-docker').retired_at).not.toBeNull();
  });

  it('offers no Unpair button while threads run, and says to drain first', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('k8s-prod');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    expect(dialog.getByText('Drain it first: 1 thread is running.')).toBeVisible();
    expect(dialog.getByText('Draining lets them finish before you unpair.')).toBeVisible();
    expect(dialog.queryByRole('button', { name: 'Unpair runner' })).toBeNull();
    // The footer says Close (mockup); the dialog's own X is a Close too.
    expect(dialog.getAllByRole('button', { name: 'Close' }).length).toBeGreaterThan(0);
    expect(dialog.queryByRole('button', { name: 'Cancel' })).toBeNull();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('says a draining runner with threads must wait for them to finish', async () => {
    seedRunnerStates();
    await open(URL);
    const { user, drawer } = await openDrawer('mac-mini');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    expect(dialog.getByText('1 thread is still running.')).toBeVisible();
    expect(dialog.getByText('Unpair it when they finish.')).toBeVisible();
  });

  it.each([
    [
      'runner_in_use',
      'Drain it first: 2 threads are running',
      /Drain it first: 2 threads are running/,
    ],
    ['runner_managed', undefined, /managed local runner.*has its own switch/],
    ['runner_retired', undefined, /was unpaired.*cannot be changed any more/],
  ])('words a %s refusal in the dialog', async (reason, detail, words) => {
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    server.use(
      http.post('/api/v1/admin/runners/:name\\:unpair', () =>
        problemBody(409, 'conflict', { reason, ...(detail ? { detail } : {}) }),
      ),
    );
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    await user.click(dialog.getByRole('button', { name: 'Unpair runner' }));
    expect(await dialog.findByText(words)).toBeVisible();
    expect(screen.getByRole('dialog', { name: /^Unpair / })).toBeVisible();
  });

  it('asks for a recent sign-in to unpair', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, drawer } = await openDrawer('lab-docker');
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    const dialog = await unpairDialog();
    await user.click(dialog.getByRole('button', { name: 'Unpair runner' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
    expect(runner('lab-docker').retired_at).toBeNull();
  });
});

describe('unpaired runners (OV4e)', () => {
  it('open read-only, with the unpaired note and no way to change them', async () => {
    seedRunnerStates();
    await open(URL);
    const { drawer } = await openDrawer('old-lab');
    expect(await drawer.findByText(/Unpaired on [A-Z][a-z]{2} \d+\./)).toBeVisible();
    expect(drawer.getByText(/Suspended threads that were on it can be continued/)).toBeVisible();
    expect(drawer.getByText('Docker runner · read only')).toBeVisible();
    for (const name of ['Edit', 'Enable', 'Disable', 'Drain', 'Unpair', 'Make default']) {
      expect(drawer.queryByRole('button', { name })).toBeNull();
    }
  });

  it('offers Retry sign-out while the sign-out is pending, and :unpair again retries it', async () => {
    seedRunnerStates();
    await open(URL);
    const { user, drawer } = await openDrawer('old-lab');
    expect(await drawer.findByText('Sign-out is pending.')).toBeVisible();
    await user.click(drawer.getByRole('button', { name: 'Retry sign-out' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/admin/runners/old-lab:unpair' });
    });
    expect(await screen.findByText('old-lab: the account is signed out')).toBeVisible();
    await waitFor(() => {
      expect(drawer.queryByRole('button', { name: 'Retry sign-out' })).toBeNull();
    });
    expect(drawer.queryByText('Sign-out is pending.')).toBeNull();
    expect(runner('old-lab').signout_pending).toBe(false);
  });

  it('says so when the sign-out is still pending after a retry', async () => {
    seedRunnerStates();
    mockRunners.signoutFails = true;
    await open(URL);
    const { user, drawer } = await openDrawer('old-lab');
    await user.click(await drawer.findByRole('button', { name: 'Retry sign-out' }));
    expect(await drawer.findByText('Sign-out is still pending')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Retry sign-out' })).toBeVisible();
  });

  it('shows no Retry sign-out once everything is signed out', async () => {
    seedRunnerStates();
    runner('old-lab').signout_pending = false;
    await open(URL);
    const { drawer } = await openDrawer('old-lab');
    expect(await drawer.findByText('Docker runner · read only')).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Retry sign-out' })).toBeNull();
  });
});

describe('defaults and draining (OV4e)', () => {
  it('words the refusal of a draining runner as the default', async () => {
    seedRunnerStates();
    await open(URL);
    const { user, drawer } = await openDrawer('mac-mini');
    await user.click(drawer.getByRole('button', { name: 'Make default' }));
    expect(await drawer.findByText('Choose a runner that takes new threads.')).toBeVisible();
    expect(mockRunners.instanceDefault).toBeUndefined();
  });
});
