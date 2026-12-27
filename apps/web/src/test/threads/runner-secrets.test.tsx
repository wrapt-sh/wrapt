import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { mockRunners } from '@/mocks/runners';
import { mockState } from '@/mocks/state';
import { open, queryClient, server, setupThreadsWorld } from './harness';

/*
 * The Secrets section of the runner drawer (OS4b-5, ADR-0117; mockup `rnSecrets`,
 * `MODALS.runnersecret`, `MODALS.runnersecretdel`): the `store:` names a profile references with a
 * Set or Missing state, a write-only dialog to set or rotate a value, a confirm to delete one, the
 * step-up prompt, and `env:` and `file:` references that stay read-only. A value is typed into the
 * dialog only: it is never rendered back, cached or logged. Fictional data only.
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
});

const URL = '/admin/threads.runners';
const SECRETS = '/api/v1/admin/runners/:name/secrets';
const SECRET = '/api/v1/admin/runners/:name/secrets/:secret';
const lastWrite = () => mockRunners.writes.at(-1);
const KUBECONFIG =
  'apiVersion: v1\nkind: Config\nclusters:\n- name: staging\n  cluster:\n    server: https://staging.example:6443\n';
const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

const openDrawer = async (name: string) => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole('row', { name: `Open ${name}` }));
  const drawer = within(await screen.findByRole('dialog', { name }));
  const secrets = within(drawer.getByRole('region', { name: 'Secrets' }));
  return { user, drawer, secrets };
};
const rowOf = (secrets: { getByText: (text: string) => HTMLElement }, name: string) => {
  const row = secrets.getByText(name).closest('li');
  if (!row) throw new Error(`no row for ${name}`);
  return within(row);
};
const dialogOf = async (name: string) => within(await screen.findByRole('dialog', { name }));
const closed = (name: string) =>
  waitFor(() => {
    expect(screen.queryByRole('dialog', { name })).toBeNull();
  });
/** Everything a person could read in the page, the query cache, the mutation cache and the log. */
const everywhere = () =>
  [
    document.body.textContent,
    JSON.stringify(
      queryClient
        .getQueryCache()
        .getAll()
        .map((q) => q.state.data),
    ),
    JSON.stringify(
      queryClient
        .getMutationCache()
        .getAll()
        .map((m) => m.state),
    ),
    JSON.stringify(mockRunners.writes),
  ].join('\n');

describe('the list', () => {
  it('lists the store: names a profile references with Set and Missing', async () => {
    await open(URL);
    const staging = await openDrawer('k8s-staging');
    const set = rowOf(staging.secrets, 'staging-kubeconfig');
    expect(await set.findByText('Set')).toBeVisible();
    expect(set.getByText('kubeconfig')).toBeVisible();
    expect(set.getByRole('button', { name: 'Rotate staging-kubeconfig' })).toBeVisible();
    expect(set.getByRole('button', { name: 'Delete staging-kubeconfig' })).toBeVisible();
    expect(staging.secrets.queryByText(/A missing secret stops this runner/)).toBeNull();
  });

  it('flags a referenced name that is not set, with the warning', async () => {
    await open(URL);
    const lab = await openDrawer('lab-docker');
    const row = rowOf(lab.secrets, 'lab-docker-host');
    expect(await row.findByText('Missing')).toBeVisible();
    expect(row.getByRole('button', { name: 'Set lab-docker-host' })).toBeVisible();
    expect(row.queryByRole('button', { name: /Delete/ })).toBeNull();
    expect(lab.secrets.getByText(/A missing secret stops this runner/)).toBeVisible();
  });

  it('flags a set name nothing references, with Delete only', async () => {
    await open(URL);
    const staging = await openDrawer('k8s-staging');
    const row = rowOf(staging.secrets, 'previous-kubeconfig');
    expect(await row.findByText('Not referenced')).toBeVisible();
    expect(row.getByRole('button', { name: 'Delete previous-kubeconfig' })).toBeVisible();
    expect(row.queryByRole('button', { name: /Set|Rotate/ })).toBeNull();
  });

  it('keeps env: and file: references read-only, with a hint that they live on the controller', async () => {
    await open(URL);
    const prod = await openDrawer('k8s-prod');
    expect(prod.secrets.getByText('file:k8s-prod.kubeconfig')).toBeVisible();
    expect(
      prod.secrets.getByText(
        'References only. The control plane reads the value itself, from its own environment or files.',
      ),
    ).toBeVisible();
    expect(prod.secrets.queryAllByRole('button')).toHaveLength(0);
  });

  it('says there is nothing when a profile references nothing and nothing is stored', async () => {
    await open(URL);
    const def = await openDrawer('default');
    expect(await def.secrets.findByText(/Name a stored secret in Edit as/)).toBeVisible();
  });

  it('words a failed read of the names and shows no Missing or Set state', async () => {
    server.use(http.get(SECRETS, () => problemBody(500, 'internal')));
    await open(URL);
    const lab = await openDrawer('lab-docker');
    expect(await lab.secrets.findByText('Could not load the stored secret names.')).toBeVisible();
    expect(lab.secrets.queryByText('Missing')).toBeNull();
    expect(lab.secrets.queryByRole('button', { name: 'Rotate lab-docker-host' })).toBeNull();
    expect(lab.secrets.queryByRole('button', { name: 'Delete lab-docker-host' })).toBeNull();
    expect(lab.secrets.getByText('lab-docker-host')).toBeVisible();
  });

  it('still shows the error note, not None, when the names fail and nothing is referenced', async () => {
    server.use(http.get(SECRETS, () => problemBody(500, 'internal')));
    await open(URL);
    const def = await openDrawer('default');
    expect(await def.secrets.findByText('Could not load the stored secret names.')).toBeVisible();
    expect(def.secrets.queryByText(/Name a stored secret in Edit as/)).toBeNull();
  });
});

describe('Set and Rotate', () => {
  it('opens an empty masked field, sends { value }, closes and says it is set', async () => {
    let received: unknown;
    let path = '';
    server.use(
      http.patch(SECRET, async ({ request }) => {
        received = await request.json();
        path = new globalThis.URL(request.url).pathname;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    const field = dialog.getByLabelText('Value');
    expect(field).toHaveValue('');
    expect(field).toHaveAttribute('autocomplete', 'off');
    expect(field).toHaveClass('[-webkit-text-security:disc]');
    expect(dialog.getByText(/the value is stored sealed and never shown again/)).toBeVisible();
    await user.type(field, 'tcp://lab.example:2376');
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    await closed('Set lab-docker-host');
    expect(received).toEqual({ value: 'tcp://lab.example:2376' });
    expect(path).toBe('/api/v1/admin/runners/lab-docker/secrets/lab-docker-host');
    expect(await secrets.findByText('lab-docker-host is set.')).toBeVisible();
  });

  it('shows Set after a set, and the value appears nowhere', async () => {
    const value = 'tcp://lab.example:2376';
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.type(dialog.getByLabelText('Value'), value);
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    await closed('Set lab-docker-host');
    const row = rowOf(secrets, 'lab-docker-host');
    expect(await row.findByText('Set')).toBeVisible();
    expect(row.queryByText('Missing')).toBeNull();
    expect(mockRunners.secrets.get('lab-docker')?.has('lab-docker-host')).toBe(true);
    expect(lastWrite()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/admin/runners/lab-docker/secrets/lab-docker-host',
      body: { value: '<redacted>' },
    });
    expect(screen.queryByDisplayValue(value)).toBeNull();
    expect(everywhere()).not.toContain(value);
  });

  it('rotates a set secret with its own wording', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Rotate staging-kubeconfig' }));
    const dialog = await dialogOf('Rotate staging-kubeconfig');
    expect(dialog.getByText(/replaces the old one at once/)).toBeVisible();
    await user.type(dialog.getByLabelText('Value'), 'rotated-value-1');
    await user.click(dialog.getByRole('button', { name: 'Rotate secret' }));
    await closed('Rotate staging-kubeconfig');
    expect(await secrets.findByText('staging-kubeconfig is rotated.')).toBeVisible();
    expect(everywhere()).not.toContain('rotated-value-1');
  });

  it('sends a multi-line value with its line breaks intact', async () => {
    let received: { value?: string } = {};
    server.use(
      http.patch(SECRET, async ({ request }) => {
        received = (await request.json()) as { value?: string };
        return new HttpResponse(null, { status: 204 });
      }),
    );
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.click(dialog.getByLabelText('Value'));
    await user.paste(KUBECONFIG);
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    await closed('Set lab-docker-host');
    expect(received.value).toBe(KUBECONFIG);
  });

  it('blocks an empty value in the dialog and sends nothing', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    expect(await dialog.findByText('Enter a value.')).toBeVisible();
    expect(mockRunners.writes).toHaveLength(0);
  });

  it('does not send anything on Cancel', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.type(dialog.getByLabelText('Value'), 'never-sent-value');
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await closed('Set lab-docker-host');
    expect(mockRunners.writes).toHaveLength(0);
    expect(everywhere()).not.toContain('never-sent-value');
  });

  it('asks for a recent sign-in, closes the dialog and changes nothing', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.type(dialog.getByLabelText('Value'), 'step-up-value');
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    await closed('Set lab-docker-host');
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(secrets.queryByText('lab-docker-host is set.')).toBeNull();
    expect(rowOf(secrets, 'lab-docker-host').getByText('Missing')).toBeVisible();
    expect(mockRunners.secrets.get('lab-docker')).toBeUndefined();
    expect(everywhere()).not.toContain('step-up-value');
  });

  it.each([
    [
      'a refused value',
      () => problemBody(422, 'validation_failed', { detail: 'The value is longer than 64 KiB.' }),
      'The value is longer than 64 KiB.',
    ],
    ['an unknown runner', () => problemBody(404, 'not_found'), 'This runner no longer exists.'],
    [
      'a network failure',
      () => HttpResponse.error(),
      'Could not reach the server. The change may or may not have been saved; reload the list to check.',
    ],
  ])('words %s in the dialog and does not echo the value', async (_label, answer, words) => {
    server.use(http.patch(SECRET, answer));
    await open(URL);
    const { user, secrets } = await openDrawer('lab-docker');
    await user.click(await secrets.findByRole('button', { name: 'Set lab-docker-host' }));
    const dialog = await dialogOf('Set lab-docker-host');
    await user.type(dialog.getByLabelText('Value'), 'echo-check-value');
    await user.click(dialog.getByRole('button', { name: 'Set secret' }));
    const alert = await dialog.findByRole('alert');
    expect(alert).toHaveTextContent(words);
    expect(alert).not.toHaveTextContent('echo-check-value');
    expect(screen.getByRole('dialog', { name: 'Set lab-docker-host' })).toBeVisible();
    expect(
      JSON.stringify(
        queryClient
          .getQueryCache()
          .getAll()
          .map((q) => q.state.data),
      ),
    ).not.toContain('echo-check-value');
  });
});

describe('a request that outlives its dialog', () => {
  const gate = () => {
    let release: () => void = () => undefined;
    const open = new Promise<void>((resolve) => {
      release = resolve;
    });
    return { open, release };
  };

  it('does not close or empty a new Set dialog opened before the first request finished', async () => {
    const held = gate();
    let calls = 0;
    server.use(
      http.patch(SECRET, async () => {
        calls += 1;
        if (calls === 1) await held.open;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Rotate staging-kubeconfig' }));
    const first = await dialogOf('Rotate staging-kubeconfig');
    await user.type(first.getByLabelText('Value'), 'first-value');
    await user.click(first.getByRole('button', { name: 'Rotate secret' }));
    await waitFor(() => {
      expect(calls).toBe(1);
    });
    await user.click(first.getByRole('button', { name: 'Cancel' }));
    await closed('Rotate staging-kubeconfig');
    await user.click(await secrets.findByRole('button', { name: 'Rotate staging-kubeconfig' }));
    const second = await dialogOf('Rotate staging-kubeconfig');
    await user.type(second.getByLabelText('Value'), 'second-value');
    held.release();
    await waitFor(() => {
      expect(mockRunners.secrets.get('k8s-staging')?.has('staging-kubeconfig')).toBe(true);
    });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.getByRole('dialog', { name: 'Rotate staging-kubeconfig' })).toBeVisible();
    expect(second.getByLabelText('Value')).toHaveValue('second-value');
  });

  it('does not close a Delete dialog opened before the first Set finished', async () => {
    const held = gate();
    server.use(
      http.patch(SECRET, async () => {
        await held.open;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Rotate staging-kubeconfig' }));
    const first = await dialogOf('Rotate staging-kubeconfig');
    await user.type(first.getByLabelText('Value'), 'first-value');
    await user.click(first.getByRole('button', { name: 'Rotate secret' }));
    await user.click(first.getByRole('button', { name: 'Cancel' }));
    await closed('Rotate staging-kubeconfig');
    await user.click(await secrets.findByRole('button', { name: 'Delete previous-kubeconfig' }));
    await dialogOf('Delete previous-kubeconfig?');
    held.release();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.getByRole('dialog', { name: 'Delete previous-kubeconfig?' })).toBeVisible();
    expect(secrets.queryByText('staging-kubeconfig is rotated.')).toBeNull();
  });
});

describe('Delete', () => {
  it('asks to confirm and sends nothing on Cancel', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Delete previous-kubeconfig' }));
    const dialog = await dialogOf('Delete previous-kubeconfig?');
    expect(dialog.getByText(/Nothing references this secret/)).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await closed('Delete previous-kubeconfig?');
    expect(mockRunners.writes).toHaveLength(0);
    expect(rowOf(secrets, 'previous-kubeconfig').getByText('Not referenced')).toBeVisible();
  });

  it('sends DELETE on Confirm and the name leaves the list', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Delete previous-kubeconfig' }));
    const dialog = await dialogOf('Delete previous-kubeconfig?');
    await user.click(dialog.getByRole('button', { name: 'Delete secret' }));
    await closed('Delete previous-kubeconfig?');
    expect(lastWrite()).toMatchObject({
      method: 'DELETE',
      path: '/api/v1/admin/runners/k8s-staging/secrets/previous-kubeconfig',
    });
    expect(lastWrite()?.idempotencyKey).toBeTruthy();
    expect(await secrets.findByText('previous-kubeconfig is deleted.')).toBeVisible();
    await waitFor(() => {
      expect(secrets.queryByText('Not referenced')).toBeNull();
    });
    expect(mockRunners.secrets.get('k8s-staging')?.has('previous-kubeconfig')).toBe(false);
  });

  it('names the referencing profile and shows the name as Missing afterwards', async () => {
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Delete staging-kubeconfig' }));
    const dialog = await dialogOf('Delete staging-kubeconfig?');
    expect(dialog.getByText(/k8s-staging still names/)).toBeVisible();
    expect(dialog.getByText('store:staging-kubeconfig')).toBeVisible();
    expect(dialog.getByText('store:staging-kubeconfig').tagName).toBe('SPAN');
    await user.click(dialog.getByRole('button', { name: 'Delete secret' }));
    await closed('Delete staging-kubeconfig?');
    expect(await rowOf(secrets, 'staging-kubeconfig').findByText('Missing')).toBeVisible();
  });

  it('asks for a recent sign-in and changes nothing', async () => {
    mockState.stepUpRequired = true;
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Delete previous-kubeconfig' }));
    const dialog = await dialogOf('Delete previous-kubeconfig?');
    await user.click(dialog.getByRole('button', { name: 'Delete secret' }));
    await closed('Delete previous-kubeconfig?');
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(secrets.queryByText('previous-kubeconfig is deleted.')).toBeNull();
    expect(mockRunners.secrets.get('k8s-staging')?.has('previous-kubeconfig')).toBe(true);
  });

  it('words a refusal in the dialog', async () => {
    server.use(http.delete(SECRET, () => problemBody(404, 'not_found')));
    await open(URL);
    const { user, secrets } = await openDrawer('k8s-staging');
    await user.click(await secrets.findByRole('button', { name: 'Delete previous-kubeconfig' }));
    const dialog = await dialogOf('Delete previous-kubeconfig?');
    await user.click(dialog.getByRole('button', { name: 'Delete secret' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('This runner no longer exists.');
  });
});
