import type { RunnerPairing, RunnerServer, ServerDestroyCheck } from '@wrapt/api-client/platform';
import { screen, waitFor, within, type BoundFunctions, type queries } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { mockRunners } from '@/mocks/runners';
import {
  SERVER_CLOCK,
  SERVER_FINGERPRINT,
  type StoredServer,
} from '@/mocks/runner-servers-fixtures';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * The cloud servers on Admin > Runners (OV4d; mockup `cloud-runners.js`: `crServerSection`,
 * `crStateNote`, `MODALS.cloudestroy`, `MODALS.runnerunpair`): the drawer's Server section, the
 * Destroy server dialog with what remains on the server, the notes for servers that have not
 * paired (not in the mockup: it assumes a runner row exists from the start) and the unpair
 * refusal while the server still holds work.
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
});

const PAGE = '/admin/threads.runners';
const SERVERS = '/api/v1/admin/runner-servers';
const DROPLETS = 'https://cloud.digitalocean.com/droplets';
type User = ReturnType<typeof userEvent.setup>;
type Scope = BoundFunctions<typeof queries>;

const problemBody = (status: number, code: string, extra: Record<string, unknown> = {}) =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

const stored = (name: string): StoredServer => {
  const found = mockRunners.servers.find((s) => s.view.name === name);
  if (!found) throw new Error(name);
  return found;
};
/** Nothing is kept on the server and no thread runs on it. */
const clearWork = (name: string) => {
  const s = stored(name);
  s.work = s.view.profiles.map((profile) => ({ name: profile, remaining: [], hidden: [] }));
};
const viewOf = (name: string, over: Partial<RunnerServer>): RunnerServer => ({
  ...structuredClone(stored(name).view),
  ...over,
});
/** What the server answers for itself, whatever the mock holds. */
const answerWith = (view: RunnerServer) => {
  server.use(http.get(`${SERVERS}/${view.id}`, () => HttpResponse.json(view)));
};

const openDrawer = async (name: string) => {
  await open(PAGE);
  const user = userEvent.setup();
  await user.click(await screen.findByRole('row', { name: `Open ${name}` }));
  return { user, drawer: within(await screen.findByRole('dialog', { name })) };
};
const sectionOf = async (drawer: Scope) =>
  within(await drawer.findByRole('region', { name: 'Server' }));
/** The value beside a label of the section's rows. */
const rowValue = (section: Scope, label: string): string => {
  const term = section.getByText(label, { selector: 'dt' });
  return term.nextElementSibling?.textContent ?? '';
};
/** The note whose text holds `text`, in any of its parts. */
const findNote = async (scope: Scope, text: string, timeout = 1000) =>
  (
    await scope.findAllByText(
      (_, element) => element?.tagName === 'SPAN' && element.textContent.includes(text),
      undefined,
      { timeout },
    )
  )[0];
const hasNote = (scope: Scope, text: string): boolean =>
  scope.queryAllByText(
    (_, element) => element?.tagName === 'SPAN' && element.textContent.includes(text),
  ).length > 0;
const STUCK =
  'Reconnect DigitalOcean, or delete it in DigitalOcean and choose "I will delete it myself".';
const writes = (suffix: string) => mockRunners.writes.filter((w) => w.path.endsWith(suffix));

const openDestroy = async (user: User, drawer: Scope, name: string) => {
  await user.click(await drawer.findByRole('button', { name: 'Destroy server' }));
  return within(await screen.findByRole('dialog', { name }));
};

describe('the Server section', () => {
  it('lists the company DigitalOcean server before Capabilities', async () => {
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Provider')).toBe('DigitalOcean');
    expect(rowValue(section, 'Region')).toBe('nyc3');
    expect(rowValue(section, 'Size')).toBe('s-4vcpu-8gb · $48 a month');
    expect(rowValue(section, 'Address')).toBe('203.0.113.24');
    expect(rowValue(section, 'Created by')).toBe('Tom Becker on Nov 28');
    expect(rowValue(section, 'Created with')).toBe(
      'Company account: Example Team (ops@example.com)',
    );
    expect(rowValue(section, 'Serves')).toBe('do-build-1, do-build-2');
    expect(
      section.getByText(
        'Delete the server and retire every runner on it. Work kept on it is lost.',
      ),
    ).toBeVisible();
    expect(section.getByRole('button', { name: 'Destroy server' })).toBeVisible();
    const serverSection = drawer.getByRole('region', { name: 'Server' });
    const capabilities = drawer.getByRole('region', { name: 'Capabilities' });
    expect(serverSection.compareDocumentPosition(capabilities)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
  });

  it('lists the AWS server by the hour and names the account the link was opened in', async () => {
    const { drawer } = await openDrawer('aws-ci-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Provider')).toBe('AWS');
    expect(rowValue(section, 'Region')).toBe('eu-west-1');
    expect(rowValue(section, 'Size')).toBe('t3.large · $0.083 an hour');
    expect(rowValue(section, 'Created with')).toBe('The AWS account Gwen Hart opened the link in');
    expect(section.queryByText('Serves', { selector: 'dt' })).toBeNull();
  });

  it('names the other person whose own DigitalOcean account made the server', async () => {
    const { drawer } = await openDrawer('do-ann-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Region')).toBe('fra1');
    expect(rowValue(section, 'Size')).toBe('s-2vcpu-4gb · $24 a month');
    expect(rowValue(section, 'Created with')).toBe(
      'Ines Moreau’s own DigitalOcean account (ines@wrapt.example)',
    );
  });

  it('shows the final state last for a runner that was unpaired with its server', async () => {
    const { drawer } = await openDrawer('do-old-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText('Destroyed', { selector: 'span' })).toBeVisible();
    expect(await findNote(section, 'Destroyed on Nov 30 by Tom Becker.')).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
    const headings = drawer.getAllByRole('heading', { level: 3 });
    expect(headings.at(-1)).toHaveTextContent('Server');
  });

  it('has no Server section for a runner no server was created for', async () => {
    const { drawer } = await openDrawer('default');
    await drawer.findByText('State');
    expect(drawer.queryByRole('region', { name: 'Server' })).toBeNull();
  });
});

describe('the state of the server', () => {
  const cases: [string, Partial<RunnerServer>, string, string][] = [
    [
      'creating',
      { state: 'creating', pairing: null },
      'Creating',
      'Wrapt is creating the server and installing the runner. This takes a few minutes.',
    ],
    [
      'not paired',
      { state: 'running', pairing: null },
      'Not paired',
      'The server is up, but the runner has not paired. The setup may have failed; check the server’s console.',
    ],
    [
      'deleted outside Wrapt',
      { state: 'gone' },
      'Deleted outside Wrapt',
      'This server was deleted outside Wrapt. Threads cannot start on it. Retire the runner, or create a new server.',
    ],
  ];
  it.each(cases)(
    '%s: the pill and its note, with Destroy server offered',
    async (_, over, pill, note) => {
      answerWith(viewOf('do-build-1', over));
      const { drawer } = await openDrawer('do-build-1');
      const section = await sectionOf(drawer);
      expect(await section.findByText(pill)).toBeVisible();
      expect(await findNote(section, note)).toBeVisible();
      expect(section.getByRole('button', { name: 'Destroy server' })).toBeVisible();
    },
  );

  it('destroying: says why it is not finished, and offers Destroy server to finish by hand', async () => {
    answerWith(
      viewOf('do-build-1', { state: 'destroying', error: 'DigitalOcean did not answer.' }),
    );
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText('Destroying', { selector: 'span' })).toBeVisible();
    expect(await findNote(section, 'Destroying. DigitalOcean did not answer.')).toBeVisible();
    expect(section.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  });

  it('destroying without a reason: Wrapt finishes it on its own', async () => {
    answerWith(viewOf('do-build-1', { state: 'destroying', error: null }));
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    expect(
      await findNote(
        section,
        'Wrapt is deleting the server at DigitalOcean. It finishes on its own; the runner is already retired.',
      ),
    ).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('destroyed: says when and by whom, and offers no button', async () => {
    answerWith(
      viewOf('do-build-1', {
        state: 'destroyed',
        destroyed_at: '2026-12-02T10:00:00.000Z',
        destroyed_by: 'Maya Lind',
      }),
    );
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    expect(await findNote(section, 'Destroyed on Dec 2 by Maya Lind.')).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('released at DigitalOcean: delete the droplet yourself, with the link', async () => {
    answerWith(viewOf('do-build-1', { state: 'released' }));
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText('Delete the droplet in DigitalOcean')).toBeVisible();
    expect(await findNote(section, 'Delete the droplet yourself.')).toBeVisible();
    const link = section.getByRole('link', { name: 'Open DigitalOcean' });
    expect(link).toHaveAttribute('href', DROPLETS);
    expect(link).toHaveAttribute('target', '_blank');
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('released at AWS: delete the stack yourself, with the stack link', async () => {
    const stack = stored('aws-ci-1').view.stack_url ?? '';
    answerWith(viewOf('aws-ci-1', { state: 'released' }));
    const { drawer } = await openDrawer('aws-ci-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText('Delete the stack in AWS')).toBeVisible();
    expect(await findNote(section, 'Delete the stack yourself.')).toBeVisible();
    expect(section.getByRole('link', { name: 'Open the AWS stack list' })).toHaveAttribute(
      'href',
      stack,
    );
  });

  it('a runner that was unpaired and left its server running still offers Destroy server', async () => {
    answerWith(viewOf('do-old-1', { state: 'running' }));
    const { drawer } = await openDrawer('do-old-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(section.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  });

  it('a runner that was unpaired with its server destroyed has no Destroy server button', async () => {
    const { drawer } = await openDrawer('do-old-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText('Destroyed', { selector: 'span' })).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });
});

/** A check with the work of one profile. */
const checkOf = (
  remaining: ServerDestroyCheck['profiles'][number]['remaining'],
  over: Partial<ServerDestroyCheck> = {},
  hidden: ServerDestroyCheck['profiles'][number]['hidden'] = [],
): ServerDestroyCheck => ({
  allowed: false,
  purgeable: 0,
  profiles: [{ name: 'do-build-1', remaining, hidden }],
  ...over,
});
const KEPT = [
  {
    thread: 'TH-181',
    title: 'Tidy the release notes script',
    owner: 'Gwen Hart',
    kind: 'kept' as const,
    holds: ['workspace', 'snapshot'],
  },
  {
    thread: 'TH-199',
    title: 'Sketch the pricing page copy',
    owner: 'Tom Becker',
    kind: 'kept' as const,
    holds: ['workspace'],
  },
];
const serveCheck = (check: () => ServerDestroyCheck) => {
  server.use(http.get(`${SERVERS}/:id/destroy-check`, () => HttpResponse.json(check())));
};

describe('Destroy server: what remains', () => {
  it('is blocked by a running thread: it says End it first and offers no purge', async () => {
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(dialog.getByText('DigitalOcean · nyc3 · s-4vcpu-8gb')).toBeVisible();
    expect(await dialog.findByText('TH-212')).toBeVisible();
    expect(dialog.getByText('Fix the flaky ledger export test')).toBeVisible();
    expect(dialog.getByText(/· Maya Lind · running/)).toBeVisible();
    expect(dialog.getAllByText('End it first')).toHaveLength(2);
    expect(dialog.getByText('Runners on this server')).toBeVisible();
    expect(await findNote(dialog, '2 threads are still running or paused on it.')).toBeVisible();
    expect(dialog.queryByRole('button', { name: /^Purge kept work/ })).toBeNull();
    expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
    expect(dialog.getByRole('button', { name: 'Cancel' })).toBeEnabled();
  });

  it('is blocked by kept work: Purge kept work, then purging, then clear', async () => {
    let phase: 'kept' | 'purging' | 'clear' = 'kept';
    const purging = KEPT.map((r) => ({ ...r, kind: 'purging' as const }));
    serveCheck(() =>
      phase === 'kept'
        ? checkOf(KEPT, { purgeable: 3 })
        : phase === 'purging'
          ? checkOf(purging)
          : checkOf([], { allowed: true }),
    );
    server.use(
      http.post(`${SERVERS}/:id\\:purge`, () => {
        phase = 'purging';
        return HttpResponse.json(checkOf(purging));
      }),
    );
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(
      await findNote(
        dialog,
        'Kept work of ended threads: 3 (workspaces and snapshots). Purging removes it.',
      ),
    ).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Purge kept work (3)' }));
    const busy = await dialog.findByRole('button', { name: 'Purging…' });
    expect(busy).toBeDisabled();
    expect(await dialog.findByText('Purging kept work: 0 of 3 removed…')).toBeVisible();
    expect(dialog.queryByRole('button', { name: /^Purge kept work/ })).toBeNull();
    // The dialog reads the check again while work is being purged.
    phase = 'clear';
    expect(
      await findNote(dialog, 'Nothing is kept on it and no thread runs on it.', 6000),
    ).toBeVisible();
    expect(dialog.queryByRole('button', { name: 'Purging…' })).toBeNull();
    expect(dialog.getByLabelText('Type do-build-1 to confirm')).toBeVisible();
  }, 15000);

  it('is blocked by a legal hold: the thread, and no way to purge it', async () => {
    serveCheck(() =>
      checkOf(
        [
          ...KEPT,
          {
            thread: 'TH-190',
            title: 'Archive the audit export',
            owner: 'Maya Lind',
            kind: 'held',
            holds: ['workspace'],
          },
        ],
        { purgeable: 3 },
      ),
    );
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(
      await findNote(
        dialog,
        'Under legal hold: workspace (TH-190). It cannot be removed. Release the hold first.',
      ),
    ).toBeVisible();
    expect(
      await findNote(
        dialog,
        '1 workspace is under legal hold. It cannot be removed, so the server cannot be destroyed until the hold is released.',
      ),
    ).toBeVisible();
    expect(dialog.queryByRole('button', { name: /^Purge kept work/ })).toBeNull();
    expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
  });

  it('counts the threads you cannot open and shows nothing else about them', async () => {
    serveCheck(() => checkOf([], {}, [{ count: 2, kind: 'kept' }]));
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    // Once in the runner's list and once in the warning.
    await waitFor(() => {
      expect(dialog.getAllByText(/2 threads you cannot open still hold work here\./)).toHaveLength(
        2,
      );
    });
    expect(dialog.queryByText(/TH-/)).toBeNull();
    expect(dialog.queryByText('End it first')).toBeNull();
    expect(dialog.queryByText(/· .* · (running|paused)/)).toBeNull();
    expect(
      await findNote(dialog, 'Their owners, or people who can open them, must end them.'),
    ).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
  });

  it('says Nothing is kept for a runner with no work', async () => {
    serveCheck(() => ({
      allowed: false,
      purgeable: 0,
      profiles: [
        {
          name: 'do-build-1',
          remaining: KEPT.slice(0, 1).map((r) => ({ ...r, kind: 'active' as const })),
          hidden: [],
        },
        { name: 'do-build-2', remaining: [], hidden: [] },
      ],
    }));
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(await dialog.findByText('Nothing is kept for it.')).toBeVisible();
  });
});

describe('Destroy server: destroying', () => {
  it('clear: typing the name enables Destroy server, which asks the provider and says so', async () => {
    clearWork('do-build-1');
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(
      await findNote(
        dialog,
        'Nothing is kept on it and no thread runs on it. Destroying deletes the server at DigitalOcean and retires both runners. This cannot be undone.',
      ),
    ).toBeVisible();
    const button = dialog.getByRole('button', { name: 'Destroy server' });
    expect(button).toBeDisabled();
    await user.type(dialog.getByLabelText('Type do-build-1 to confirm'), 'do-build');
    expect(button).toBeDisabled();
    await user.type(dialog.getByLabelText('Type do-build-1 to confirm'), '-1');
    expect(button).toBeEnabled();
    await user.click(button);
    expect(await screen.findByText('do-build-1’s server is destroyed')).toBeVisible();
    expect(writes(':destroy')).toHaveLength(1);
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'provider' });
    expect(writes(':destroy')[0]?.idempotencyKey).toBeTruthy();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Destroy do-build-1’s server?' })).toBeNull();
    });
    // The drawer shows the final state: the runner is unpaired and the server destroyed.
    const final = within(await screen.findByRole('dialog', { name: 'do-build-1' }));
    const section = await sectionOf(final);
    expect(await section.findByText('Destroyed', { selector: 'span' })).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('a runner unpaired with nothing held: its running server can still be destroyed', async () => {
    const held = stored('do-old-1');
    held.view = { ...held.view, state: 'running', destroyed_at: null, destroyed_by: null };
    const { user, drawer } = await openDrawer('do-old-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-old-1’s server?');
    await user.type(dialog.getByLabelText('Type do-old-1 to confirm'), 'do-old-1');
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    expect(await screen.findByText('do-old-1’s server is destroyed')).toBeVisible();
    expect(writes(':destroy')).toHaveLength(1);
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'provider' });
  });

  it('a delete that did not go through: only "I will delete it myself" is offered', async () => {
    clearWork('do-build-1');
    const stuck = stored('do-build-1');
    stuck.view = { ...stuck.view, state: 'destroying', error: STUCK };
    const { user, drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    expect(await findNote(section, STUCK)).toBeVisible();
    const dialog = await openDestroy(user, drawer, 'Retire the runners on do-build-1’s server?');
    expect(dialog.queryByLabelText('Type do-build-1 to confirm')).toBeNull();
    const retire = dialog.getByRole('button', { name: 'Retire the runners' });
    expect(retire).toBeDisabled();
    await user.click(dialog.getByRole('checkbox', { name: 'I will delete it myself' }));
    await user.click(retire);
    expect(
      await screen.findByText('The runners are retired. Delete the server in DigitalOcean.'),
    ).toBeVisible();
    expect(writes(':destroy')).toHaveLength(1);
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'manual' });
  });

  it('asks for a recent sign-in first', async () => {
    clearWork('do-build-1');
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    await user.type(await dialog.findByLabelText('Type do-build-1 to confirm'), 'do-build-1');
    mockState.stepUpRequired = true;
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });

  it('another person’s own account: retire the runners here and delete the droplet yourself', async () => {
    clearWork('do-ann-1');
    const { user, drawer } = await openDrawer('do-ann-1');
    const dialog = await openDestroy(user, drawer, 'Retire the runners on do-ann-1’s server?');
    expect(dialog.getByText('DigitalOcean · fra1 · s-2vcpu-4gb')).toBeVisible();
    expect(
      await findNote(
        dialog,
        'Created with Ines Moreau’s own DigitalOcean account. Only Ines can destroy it from Wrapt. You can retire the runners here and delete the droplet at DigitalOcean yourself, or ask Ines.',
      ),
    ).toBeVisible();
    expect(dialog.queryByLabelText(/^Type .* to confirm$/)).toBeNull();
    expect(dialog.getByRole('link', { name: 'Open DigitalOcean' })).toHaveAttribute(
      'href',
      DROPLETS,
    );
    const retire = dialog.getByRole('button', { name: 'Retire the runners' });
    expect(retire).toBeDisabled();
    await user.click(dialog.getByRole('checkbox', { name: 'I will delete it myself' }));
    expect(retire).toBeEnabled();
    await user.click(retire);
    expect(
      await screen.findByText('The runners are retired. Delete the server in DigitalOcean.'),
    ).toBeVisible();
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'manual' });
    const final = within(await screen.findByRole('dialog', { name: 'do-ann-1' }));
    const section = await sectionOf(final);
    expect(await section.findByText('Delete the droplet in DigitalOcean')).toBeVisible();
  });

  it('AWS: Wrapt cannot delete it; retire the runners and delete the stack yourself', async () => {
    clearWork('aws-ci-1');
    const stack = stored('aws-ci-1').view.stack_url ?? '';
    const { user, drawer } = await openDrawer('aws-ci-1');
    const dialog = await openDestroy(user, drawer, 'Retire the runners on aws-ci-1’s server?');
    expect(
      await findNote(
        dialog,
        'Wrapt cannot delete an AWS server. Retire the runners here, then delete the stack in AWS yourself. It costs money until you do.',
      ),
    ).toBeVisible();
    expect(dialog.getByText('Delete the stack in AWS.')).toBeVisible();
    expect(dialog.getByRole('link', { name: 'Open the AWS stack list' })).toHaveAttribute(
      'href',
      stack,
    );
    await user.click(dialog.getByRole('checkbox', { name: 'I will delete it myself' }));
    await user.click(dialog.getByRole('button', { name: 'Retire the runners' }));
    expect(
      await screen.findByText('The runners are retired. Delete the server in AWS.'),
    ).toBeVisible();
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'manual' });
  });

  it('403 cloud_connection_not_yours: switches to the manual form with the other-account note', async () => {
    clearWork('do-build-1');
    // The page believes the account is the signed-in person's; the server knows better.
    answerWith(
      viewOf('do-build-1', {
        connection: { scope: 'user', owner_name: 'Maya Lind', label: 'maya@wrapt.example' },
      }),
    );
    server.use(
      http.post(`${SERVERS}/:id\\:destroy`, () =>
        problemBody(403, 'forbidden', { reason: 'cloud_connection_not_yours' }),
      ),
    );
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    await user.type(await dialog.findByLabelText('Type do-build-1 to confirm'), 'do-build-1');
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    expect(
      await screen.findByRole('dialog', { name: 'Retire the runners on do-build-1’s server?' }),
    ).toBeVisible();
    const again = within(screen.getByRole('dialog', { name: /^Retire the runners on/ }));
    expect(await findNote(again, 'Only Maya can destroy it from Wrapt.')).toBeVisible();
    expect(again.getByRole('checkbox', { name: 'I will delete it myself' })).toBeVisible();
    expect(again.getByRole('button', { name: 'Retire the runners' })).toBeDisabled();
  });

  it('409 cloud_reauth_needed: says to reconnect and offers the manual form', async () => {
    clearWork('do-build-1');
    server.use(
      http.post(`${SERVERS}/:id\\:destroy`, () =>
        problemBody(409, 'conflict', { reason: 'cloud_reauth_needed' }),
      ),
    );
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    await user.type(await dialog.findByLabelText('Type do-build-1 to confirm'), 'do-build-1');
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    const again = within(
      await screen.findByRole('dialog', { name: 'Retire the runners on do-build-1’s server?' }),
    );
    expect(
      await again.findByText(
        'Reconnect DigitalOcean, or delete it in DigitalOcean and choose ‘I will delete it myself’.',
      ),
    ).toBeVisible();
    expect(again.getByRole('checkbox', { name: 'I will delete it myself' })).toBeVisible();
  });

  it('409 server_in_use: reads what remains again and says so', async () => {
    clearWork('do-build-1');
    // Work appears after the confirmation was typed; the refusal makes the dialog read again.
    let refused = false;
    let readsAfter = 0;
    server.use(
      http.get(`${SERVERS}/:id/destroy-check`, () => {
        if (refused) readsAfter += 1;
        return HttpResponse.json(
          refused ? checkOf(KEPT, { purgeable: 3 }) : checkOf([], { allowed: true }),
        );
      }),
      http.post(`${SERVERS}/:id\\:destroy`, () => {
        refused = true;
        return problemBody(409, 'conflict', {
          reason: 'server_in_use',
          detail: '2 threads still hold work on this server.',
        });
      }),
    );
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    await user.type(await dialog.findByLabelText('Type do-build-1 to confirm'), 'do-build-1');
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    expect(await dialog.findByText('2 threads still hold work on this server.')).toBeVisible();
    expect(
      await findNote(dialog, 'Kept work of ended threads: 3 (workspaces and snapshots).'),
    ).toBeVisible();
    expect(readsAfter).toBeGreaterThan(0);
    expect(dialog.getByRole('button', { name: 'Destroy server' })).toBeDisabled();
  });
});

describe('servers that have not paired', () => {
  const added = (over: Partial<RunnerServer>): StoredServer => ({
    view: {
      id: '019b0000-0000-7000-8000-0000000000b1',
      name: 'do-new-1',
      provider: 'digitalocean',
      region: 'nyc3',
      size: 's-2vcpu-4gb',
      price_hourly: 0.036,
      state: 'creating',
      connection: { scope: 'org', label: 'Example Team (ops@example.com)' },
      profiles: [],
      created_at: SERVER_CLOCK,
      created_by: 'Maya Lind',
      ...over,
    },
    work: [],
    advances: false,
    steps: 0,
    pairingId: null,
    willFail: false,
  });

  it('shows nothing when every server serves a profile', async () => {
    await open(PAGE);
    await screen.findByRole('row', { name: 'Open do-build-1' });
    expect(screen.queryByText(/The runner appears in the list once it pairs/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Remove' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('creating: the runner appears once it pairs; Destroy server goes to the confirmation', async () => {
    mockRunners.servers.push(added({ state: 'creating' }));
    await open(PAGE);
    const user = userEvent.setup();
    expect(
      await screen.findByText(
        'Creating do-new-1 at DigitalOcean. The runner appears in the list once it pairs.',
      ),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Destroy server' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Destroy do-new-1’s server?' }),
    );
    // Nothing runs on it: no runners to list, straight to the confirmation.
    expect(await dialog.findByLabelText('Type do-new-1 to confirm')).toBeVisible();
    expect(dialog.queryByText('Runners on this server')).toBeNull();
    await user.type(dialog.getByLabelText('Type do-new-1 to confirm'), 'do-new-1');
    await user.click(dialog.getByRole('button', { name: 'Destroy server' }));
    expect(await screen.findByText('do-new-1’s server is destroyed')).toBeVisible();
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'provider' });
    await waitFor(() => {
      expect(screen.queryByText(/Creating do-new-1 at DigitalOcean/)).toBeNull();
    });
  });

  it('up but not paired: says the setup may have failed', async () => {
    mockRunners.servers.push(
      added({ state: 'running', pairing: null, public_ipv4: '203.0.113.77' }),
    );
    await open(PAGE);
    expect(
      await screen.findByText(/do-new-1 is up at DigitalOcean, but its runner has not paired\./),
    ).toBeVisible();
    expect(screen.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  });

  const waitingFor = (name: string, provider: 'digitalocean' | 'aws' = 'digitalocean') =>
    added({
      name,
      provider,
      state: 'running',
      pairing: { state: 'pending', fingerprint: SERVER_FINGERPRINT },
      public_ipv4: '203.0.113.77',
      ...(provider === 'aws' ? { region: 'eu-west-1', size: 't3.large', connection: null } : {}),
    });
  const pendingPairing = (name: string): RunnerPairing => ({
    id: '019b0000-0000-7000-8000-000000000901',
    state: 'pending',
    method: 'token',
    profile: name,
    adopting: false,
    fingerprint: SERVER_FINGERPRINT,
    hostname: name,
    address: '203.0.113.77',
    kind: 'docker',
    backend_identity: `docker:daemon-${name}`,
    created_at: SERVER_CLOCK,
    created_by: null,
    confirmed_at: null,
    confirmed_by: null,
  });

  it('up and waiting for its fingerprint check: keeps a note with Check the fingerprint and Destroy server', async () => {
    mockRunners.servers.push(waitingFor('do-new-1'));
    mockRunners.pairings.unshift(pendingPairing('do-new-1'));
    await open(PAGE);
    expect(
      await screen.findByText(
        'do-new-1 is up at DigitalOcean and waiting for its fingerprint to be checked.',
      ),
    ).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Check the fingerprint' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  });

  it('Check the fingerprint opens the review of the pending pairing', async () => {
    mockRunners.servers.push(waitingFor('do-new-1'));
    mockRunners.pairings.unshift(pendingPairing('do-new-1'));
    await open(PAGE);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Check the fingerprint' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Check the fingerprint' }));
    // The review shows SERVER_FINGERPRINT in groups of four, as the mockup does.
    expect(
      await dialog.findByText('SHA256:Lm4Q e8Tz Wv1X k6Bn Ra3Y cHd9 UoPs 2JfG i7Ne 0Ab5 Tx'),
    ).toBeVisible();
  });

  it('an AWS server in the same state offers Check the fingerprint and Remove', async () => {
    mockRunners.servers.push(waitingFor('aws-new-1', 'aws'));
    mockRunners.pairings.unshift(pendingPairing('aws-new-1'));
    await open(PAGE);
    expect(
      await screen.findByText(
        'aws-new-1 is up at AWS and waiting for its fingerprint to be checked.',
      ),
    ).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Check the fingerprint' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Remove' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('a running server whose pairing is confirmed has no note', async () => {
    mockRunners.servers.push(
      added({
        state: 'running',
        pairing: { state: 'confirmed', fingerprint: SERVER_FINGERPRINT },
      }),
    );
    await open(PAGE);
    await screen.findByRole('row', { name: 'Open do-build-1' });
    expect(screen.queryByText(/do-new-1 is up at/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Check the fingerprint' })).toBeNull();
  });

  it('failed: says why, and Remove closes it by hand', async () => {
    mockRunners.servers.push(
      added({ state: 'failed', error: 'DigitalOcean did not create the server' }),
    );
    await open(PAGE);
    const user = userEvent.setup();
    expect(
      await screen.findByText(/do-new-1 was not created\. DigitalOcean did not create the server/),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove do-new-1’s server?' }));
    await user.click(await dialog.findByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(writes(':destroy')[0]?.body).toEqual({ mode: 'manual' });
    });
    await waitFor(() => {
      expect(screen.queryByText(/do-new-1 was not created/)).toBeNull();
    });
  });

  it('deleted outside Wrapt: Destroy server only retires', async () => {
    mockRunners.servers.push(added({ state: 'gone' }));
    await open(PAGE);
    expect(await screen.findByText(/do-new-1 was deleted outside Wrapt\./)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Destroy server' })).toBeVisible();
  });

  it('destroying: says so and offers no action', async () => {
    mockRunners.servers.push(added({ state: 'destroying', error: null }));
    await open(PAGE);
    expect(await screen.findByText(/Destroying do-new-1 at DigitalOcean\./)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Remove' })).toBeNull();
  });

  it('destroying with a reason: Destroy server finishes it by hand', async () => {
    mockRunners.servers.push(added({ state: 'destroying', error: STUCK }));
    await open(PAGE);
    expect(await screen.findByText(/Destroying do-new-1 at DigitalOcean\./)).toBeVisible();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Destroy server' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove do-new-1’s server?' }));
    expect(dialog.queryByLabelText('Type do-new-1 to confirm')).toBeNull();
    await user.click(await dialog.findByRole('button', { name: 'Remove' }));
    expect(await screen.findByText('do-new-1’s server is removed')).toBeVisible();
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'manual' });
  });

  it('an AWS server that never paired is removed by hand', async () => {
    mockRunners.servers.push(
      added({
        provider: 'aws',
        state: 'requested',
        region: 'eu-west-1',
        size: 't3.large',
        connection: null,
      }),
    );
    await open(PAGE);
    expect(
      await screen.findByText(
        'Creating do-new-1 at AWS. The runner appears in the list once it pairs.',
      ),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Destroy server' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Remove' })).toBeVisible();
  });

  it('shows nothing for a server that is destroyed or released', async () => {
    mockRunners.servers.push(
      added({ state: 'destroyed' }),
      added({ id: '019b0000-0000-7000-8000-0000000000b2', name: 'do-new-2', state: 'released' }),
    );
    await open(PAGE);
    await screen.findByRole('row', { name: 'Open do-build-1' });
    expect(screen.queryByText(/do-new-/)).toBeNull();
  });
});

describe('unpairing a runner whose server holds work', () => {
  const openUnpair = async (name: string) => {
    const { user, drawer } = await openDrawer(name);
    await user.click(await drawer.findByRole('button', { name: 'Unpair' }));
    return { user, dialog: within(await screen.findByRole('dialog', { name: `Unpair ${name}?` })) };
  };

  it('held: says to purge or end the threads, and opens Destroy server', async () => {
    const { user, dialog } = await openUnpair('do-build-2');
    expect(
      await findNote(
        dialog,
        'This runner’s server still holds work. Purge it from Destroy server, or end the threads first.',
      ),
    ).toBeVisible();
    expect(await dialog.findByText('DigitalOcean · nyc3 · s-4vcpu-8gb')).toBeVisible();
    expect(dialog.queryByRole('button', { name: 'Unpair runner' })).toBeNull();
    expect(dialog.getByText('Close', { selector: 'button' })).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Open Destroy server' }));
    const destroy = within(
      await screen.findByRole('dialog', { name: 'Destroy do-build-1’s server?' }),
    );
    expect(
      await destroy.findByText(
        'Kept work of ended threads: 1 (workspaces and snapshots). Purging removes it.',
        { exact: false },
      ),
    ).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'Unpair do-build-2?' })).toBeNull();
  });

  it('nothing held: the unpair dialog is the existing one', async () => {
    clearWork('do-build-1');
    const { dialog } = await openUnpair('do-build-2');
    expect(await dialog.findByRole('button', { name: 'Unpair runner' })).toBeVisible();
    expect(
      dialog.getByText(
        'The runner is retired for good and its account is signed out. This cannot be undone.',
      ),
    ).toBeVisible();
    expect(hasNote(dialog, 'still holds work')).toBe(false);
    expect(dialog.queryByRole('button', { name: 'Open Destroy server' })).toBeNull();
  });

  it('409 server_in_use from the request: switches to the refusal', async () => {
    clearWork('do-build-1');
    server.use(
      http.post('/api/v1/admin/runners/:name\\:unpair', () =>
        problemBody(409, 'conflict', { reason: 'server_in_use' }),
      ),
    );
    const { user, dialog } = await openUnpair('do-build-2');
    await user.click(await dialog.findByRole('button', { name: 'Unpair runner' }));
    expect(
      await findNote(
        dialog,
        'This runner’s server still holds work. Purge it from Destroy server, or end the threads first.',
      ),
    ).toBeVisible();
    expect(await dialog.findByRole('button', { name: 'Open Destroy server' })).toBeVisible();
  });
});

describe('a server made from a laptop', () => {
  const FIREWALL = 8097;
  const withFirewall = (name: string) => {
    stored(name).view.firewall_port = FIREWALL;
  };
  it('shows a Firewall row that says only the port is open', async () => {
    withFirewall('do-build-1');
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Firewall')).toBe('Only port 8097 is open');
    expect(rowValue(section, 'Address')).toBe('203.0.113.24');
  });

  it('has no Firewall row for a server that has none', async () => {
    const { drawer } = await openDrawer('do-build-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(section.queryByText('Firewall', { selector: 'dt' })).toBeNull();
  });

  it('names the firewall in the manual text, by the name DigitalOcean shows', async () => {
    withFirewall('do-ann-1');
    clearWork('do-ann-1');
    const { user, drawer } = await openDrawer('do-ann-1');
    const dialog = await openDestroy(user, drawer, 'Retire the runners on do-ann-1’s server?');
    const id = stored('do-ann-1').view.id;
    expect(
      await dialog.findByText(
        (_, element) =>
          element?.tagName === 'SPAN' &&
          element.textContent ===
            `Delete the droplet and its firewall wrapt-server-${id} in DigitalOcean.`,
      ),
    ).toBeVisible();
    expect(dialog.queryByText('Delete the droplet in DigitalOcean.')).toBeNull();
  });

  it('says Destroy deletes the server and its firewall', async () => {
    withFirewall('do-build-1');
    clearWork('do-build-1');
    const { user, drawer } = await openDrawer('do-build-1');
    const dialog = await openDestroy(user, drawer, 'Destroy do-build-1’s server?');
    expect(
      await findNote(
        dialog,
        'Nothing is kept on it and no thread runs on it. Destroying deletes the server and its firewall at DigitalOcean and retires both runners. This cannot be undone.',
      ),
    ).toBeVisible();
  });
});
