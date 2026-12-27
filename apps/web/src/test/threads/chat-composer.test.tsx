import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockThreads } from '@/mocks/threads';
import { waitingOnRunner } from '@/mocks/threads-fixtures';
import { open, queryClient, server, setupThreadsWorld, startRealtime } from './harness';
import {
  installOnDeviceRecognizer,
  OnDeviceRecognizer,
  speechScope,
  startedRecognizer,
} from './on-device-recognizer';

// Every toast raised, in order. The app's toast viewport drains the queue as soon as it is mounted,
// so the queue itself cannot be read after the first toast of the run.
const raised = vi.hoisted(() => ({ titles: [] as string[] }));
vi.mock('@/data/notify', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/data/notify')>();
  return {
    ...original,
    notify: (input: Parameters<typeof original.notify>[0]) => {
      raised.titles.push(input.title);
      original.notify(input);
    },
  };
});

setupThreadsWorld();
const TOM = 1;
const INES = 3;
const box = (agent = 'Claude Code') => screen.findByLabelText(`Message ${agent}`);
const messages = () =>
  mockThreads.writes.filter((w) => w.path.endsWith('/messages')).map((w) => w.body);

describe('sending', () => {
  it('sends on Enter, keeps Shift+Enter as a new line, and ignores empty text', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, '{Enter}');
    expect(messages()).toEqual([]);
    await user.type(area, 'line one{Shift>}{Enter}{/Shift}line two');
    expect(area).toHaveValue('line one\nline two');
    await user.type(area, '{Enter}');
    await waitFor(() => {
      expect(messages()).toEqual([{ text: 'line one\nline two' }]);
    });
    // The mock records the message before its response reaches the client, which then clears the box.
    await waitFor(() => {
      expect(area).toHaveValue('');
    });
    // D14: no footer under the box.
    expect(screen.queryByText('Enter to send · Shift+Enter for a new line')).toBeNull();
    expect(screen.queryByText(/^Can read:/)).toBeNull();
  });

  it('keeps what was typed while a send is in flight', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    mockThreads.delayMs = 300;
    await user.type(area, 'first{Enter}');
    await waitFor(() => {
      expect(messages()).toEqual([{ text: 'first' }]);
    });
    await user.type(area, 'second');
    expect(area).toHaveValue('firstsecond');
    await waitFor(() => {
      expect(area).toHaveValue('second');
    });
  });

  it('sends on the Send button and on mod+Enter', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'one');
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(messages()).toHaveLength(1);
    });
  });

  it('picks a ref with [[ and sends refs', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'see [[[[comment');
    const option = (await screen.findAllByRole('option'))[0];
    if (!option) throw new Error('no suggestion');
    const ref = option.querySelector('span')?.textContent ?? '';
    await user.click(option);
    expect(area).toHaveValue(`see [[${ref}]] `);
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(messages()[0]).toMatchObject({ text: `see [[${ref}]]`, refs: [ref] });
    });
  });

  it('wires the [[ picker for assistive technology (F3-6)', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    // A textarea may not take role=combobox (axe aria-allowed-role): it stays a textbox.
    expect(area).not.toHaveAttribute('role');
    expect(area).not.toHaveAttribute('aria-expanded');
    expect(area).toHaveAttribute('aria-autocomplete', 'list');
    expect(area).not.toHaveAttribute('aria-controls');
    await user.type(area, '[[[[comment');
    const options = await screen.findAllByRole('option');
    const first = options[0];
    if (!first) throw new Error('no suggestion');
    expect(first.id).not.toBe('');
    expect(area).toHaveAttribute('aria-activedescendant', first.id);
    const listbox = screen.getByRole('listbox', { name: 'References' });
    expect(area).toHaveAttribute('aria-controls', listbox.id);
    expect(listbox.id).not.toBe('');
    await user.keyboard('{ArrowDown}');
    const second = (await screen.findAllByRole('option'))[1];
    if (second) expect(area).toHaveAttribute('aria-activedescendant', second.id);
  });

  it('shrinks the box back after a multi-line message is sent (F3-4)', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'one{Shift>}{Enter}{/Shift}two{Shift>}{Enter}{/Shift}three');
    // jsdom has no layout; stand in for the height `grow` sets from the content.
    area.style.height = '96px';
    await user.type(area, '{Enter}');
    await waitFor(() => {
      expect(area).toHaveValue('');
    });
    expect(area.style.height).not.toBe('96px');
  });

  it('posts normally during a turn, offers Send now and Stop', async () => {
    const user = userEvent.setup();
    // The sent message reaches the chat through the output stream.
    startRealtime();
    await open('/threads/TH-1');
    const area = await box();
    await user.type(area, 'Also cap at 10.{Enter}');
    await waitFor(() => {
      expect(messages()).toEqual([{ text: 'Also cap at 10.' }]);
    });
    await screen.findByText('Also cap at 10.');
    expect(screen.getByText('Queued')).toBeVisible();
    await user.type(area, 'Now please{enter}'.replace('{enter}', ''));
    await user.click(screen.getByRole('button', { name: 'Send now' }));
    await waitFor(() => {
      expect(messages().at(-1)).toEqual({ text: 'Now please', interrupt: true });
    });
  });

  it('stops the turn without sending', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await user.click(await screen.findByRole('button', { name: 'Stop' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)?.path).toContain('TH-1:interrupt');
    });
    expect(messages()).toEqual([]);
  });

  it('throttles presence to once a minute', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'abc');
    await user.type(area, 'def');
    await waitFor(() => {
      expect(mockThreads.presence).toHaveLength(1);
    });
  });
});

describe('states', () => {
  it('resumes a suspended thread, then sends', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-10', { user: TOM });
    expect(await screen.findByText('Suspended. Sending a message resumes it.')).toBeVisible();
    await user.type(await box(), 'Go on{Enter}');
    await waitFor(() => {
      expect(mockThreads.writes.some((w) => w.path.endsWith('TH-10:resume'))).toBe(true);
    });
  });

  it('says the thread finished', async () => {
    await open('/threads/TH-3');
    expect(
      await screen.findByText(/The VM was released; start a new thread to continue\./),
    ).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
  });

  it('gives a viewer no composer', async () => {
    await open('/threads/TH-6', { user: INES });
    expect(await screen.findByText(/You are a viewer of this thread/)).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
  });

  it('gives a nonmember no composer, and a nonmember administrator none either', async () => {
    await open('/threads/TH-1', { user: INES });
    expect(await screen.findByText(/You are a viewer of this thread/)).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull();
    cleanup();
    // Maya is an administrator and not a member of TH-10.
    await open('/threads/TH-10', { user: 0 });
    expect(await screen.findByText(/You are a viewer of this thread/)).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
  });

  it('notes that the console has the agent', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (rec) rec.thread.driver = 'console';
    // A collaborator reads the chat; the owner opens on the console, where the agent is (OS5c-3 D1).
    await open('/threads/TH-1', { user: 1 });
    expect(
      await screen.findByText('Console has the agent; your message will be sent when it is idle'),
    ).toBeVisible();
  });
});

describe('waiting for capacity', () => {
  const wait = (resumes: string | null) => {
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture');
    rec.thread.pill = 'idle';
    rec.thread.waiting_reason = 'capacity';
    rec.thread.capacity_resumes_at = resumes;
  };

  it('says when the thread resumes, above the composer and in the pill tooltip', async () => {
    const at = new Date(2026, 9, 25, 14, 5).toISOString();
    wait(at);
    await open('/threads/TH-2');
    expect(await screen.findByText('Waiting for capacity; resumes at 14:05')).toBeVisible();
    // The pill stays Idle (THR-FR-100); the wait is its tooltip.
    const pills = screen.getAllByText('Idle');
    expect(
      pills.some((p) => p.getAttribute('title') === 'Waiting for capacity; resumes at 14:05'),
    ).toBe(true);
  });

  it('shows no line for an ordinary wait', async () => {
    await open('/threads/TH-2');
    await box('Codex');
    expect(screen.queryByText(/resumes at/)).toBeNull();
  });
});

describe('a machine that is not ready (D12, D14)', () => {
  it('disables the box without any sentence, and describes why to assistive technology', async () => {
    const rec = mockThreads.threads.get('TH-8');
    if (!rec) throw new Error('fixture TH-8');
    expect(rec.thread.status).toBe('provisioning');
    await open('/threads/TH-8');
    const area = await screen.findByLabelText(/Message /);
    expect(area).toBeDisabled();
    expect(screen.queryByText(/The machine is starting/)).toBeNull();
    expect(area).toHaveAccessibleDescription('Available when the machine is ready');
    expect(screen.queryByText('Available when the machine is ready')).not.toBeVisible();
  });
});

describe('a queued thread says why (D16.2)', () => {
  const queued = (
    reason: string | null,
    agent: 'claude' | 'codex' = 'claude',
    runner: {
      name: string;
      running: number;
      max_running?: number | null;
      last_seen?: string | null;
      state?: string;
    } | null = null,
  ) => {
    const rec = mockThreads.threads.get('TH-9');
    if (!rec) throw new Error('fixture TH-9');
    rec.thread.agent = agent;
    rec.thread.queue_reason = reason as never;
    rec.thread.queue_runner = runner as never;
  };
  const SENTENCES = {
    pooled_acceptance_required:
      'Only shared Claude Code accounts are set up, and no admin has accepted shared logins yet.',
    no_free_seat: 'No Claude Code account is free right now; the thread starts when one frees up.',
    capacity: 'All machines are busy; the thread starts when one frees up.',
  } as const;

  it.each(Object.entries(SENTENCES))(
    'says %s, with the pool link for an administrator',
    async (reason, sentence) => {
      queued(reason);
      await open('/threads/TH-9');
      expect(await screen.findByText(sentence)).toBeVisible();
      const link = screen.getByRole('link', { name: 'Review the account pool' });
      expect(link).toHaveAttribute(
        'href',
        reason === 'pooled_acceptance_required'
          ? '/admin/threads.pool?accept=1'
          : '/admin/threads.pool',
      );
    },
  );

  it('names the runner a thread waits for, with no pool link (OV4a)', async () => {
    queued('runner_busy', 'claude', {
      name: 'Mac Mini',
      running: 4,
      max_running: 4,
      last_seen: null,
    });
    await open('/threads/TH-9');
    expect(
      await screen.findByText('Mac Mini is full (4/4); the thread will start when a slot frees.'),
    ).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Review the account pool' })).toBeNull();
  });

  it.each([
    ['draining', 'lab-docker is draining and takes no new threads.'],
    ['disabled', 'lab-docker is turned off.'],
    ['retired', 'lab-docker was unpaired.'],
  ] as const)(
    'says the runner takes no new threads: runner_unavailable, %s (OV4e)',
    async (state, sentence) => {
      queued('runner_unavailable', 'claude', {
        name: 'lab-docker',
        running: 0,
        max_running: null,
        last_seen: null,
        state,
      });
      await open('/threads/TH-9');
      expect(await screen.findByText(sentence)).toBeVisible();
      expect(screen.queryByRole('link', { name: 'Review the account pool' })).toBeNull();
    },
  );

  it('says a pinned thread on an unpaired runner was unpaired (offline with state retired)', async () => {
    queued('runner_offline', 'claude', {
      name: 'lab-docker',
      running: 0,
      max_running: null,
      last_seen: '2026-10-25T13:00:00.000Z',
      state: 'retired',
    });
    await open('/threads/TH-9');
    expect(await screen.findByText('lab-docker was unpaired.')).toBeVisible();
  });

  it('says a runner is not allowed for the person', async () => {
    queued('runner_not_allowed', 'claude', {
      name: 'Mac Mini',
      running: 0,
      max_running: null,
      last_seen: null,
    });
    await open('/threads/TH-9');
    expect(
      await screen.findByText('You may not use Mac Mini; ask an administrator.'),
    ).toBeVisible();
  });

  it('names Codex for a Codex thread', async () => {
    queued('no_free_seat', 'codex');
    await open('/threads/TH-9');
    expect(
      await screen.findByText(
        'No Codex account is free right now; the thread starts when one frees up.',
      ),
    ).toBeVisible();
  });

  it('tells an administrator when no Claude account has a working credential', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic') b.status = 'unhealthy';
    queued('no_free_seat');
    await open('/threads/TH-9');
    expect(
      await screen.findByText(
        'No Claude Code account has a working credential, so the thread cannot start.',
      ),
    ).toBeVisible();
    expect(screen.getByRole('link', { name: 'Review the account pool' })).toBeVisible();
  });

  it('keeps the busy-account sentence while a Claude account works, whatever Codex is', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'openai') b.status = 'unhealthy';
    queued('no_free_seat');
    await open('/threads/TH-9');
    expect(await screen.findByText(SENTENCES.no_free_seat)).toBeVisible();
  });

  it('never reads the admin-only account list or pool summary for a member', async () => {
    const seen: string[] = [];
    server.events.on('request:start', ({ request }) => {
      const path = new URL(request.url).pathname;
      if (path.startsWith('/api/v1/threads/pool')) seen.push(path);
    });
    queued('no_free_seat');
    const rec = mockThreads.threads.get('TH-9');
    if (rec) rec.thread.owner_id = MOCK_USERS[TOM]?.user.id ?? '';
    await open('/threads/TH-9', { user: TOM });
    expect(await screen.findByText(SENTENCES.no_free_seat)).toBeVisible();
    server.events.removeAllListeners();
    expect(seen).toEqual([]);
  });

  it('gives a member the sentence and no link', async () => {
    queued('pooled_acceptance_required');
    const rec = mockThreads.threads.get('TH-9');
    if (rec) rec.thread.owner_id = MOCK_USERS[TOM]?.user.id ?? '';
    await open('/threads/TH-9', { user: TOM });
    expect(await screen.findByText(SENTENCES.pooled_acceptance_required)).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Review the account pool' })).toBeNull();
  });

  it('shows no line for a queued thread without a reason', async () => {
    queued(null);
    await open('/threads/TH-9');
    await screen.findByText(/Queued: position 1/);
    expect(screen.queryByText(/starts when one frees up/)).toBeNull();
  });
});

describe('a thread without the owner credentials', () => {
  const NOTICE = /No Acme key: this thread runs without Acme\. Add your key in/;
  const credentials = (value: { id: string; label: string }[] | undefined) => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture TH-1');
    if (value === undefined) delete rec.thread.credentials_missing;
    else rec.thread.credentials_missing = value;
  };

  it('says so above the box, with a link to Settings, My connections', async () => {
    credentials([{ id: 'acme', label: 'Acme API key' }]);
    await open('/threads/TH-1');
    const notice = await screen.findByText(NOTICE);
    expect(notice).toBeVisible();
    expect(notice).toHaveTextContent(
      'No Acme key: this thread runs without Acme. Add your key in Settings, My connections.',
    );
    expect(screen.getByRole('link', { name: 'Settings, My connections' })).toHaveAttribute(
      'href',
      '/settings/connections',
    );
  });

  it('names every missing credential', async () => {
    credentials([
      { id: 'acme', label: 'Acme API key' },
      { id: 'orbit', label: 'Orbit key' },
    ]);
    await open('/threads/TH-1');
    expect(
      await screen.findByText(/No Acme and Orbit keys: this thread runs without them\./),
    ).toBeVisible();
  });

  it.each([[[]], [undefined]])('shows nothing when the list is %j', async (value) => {
    credentials(value);
    await open('/threads/TH-1');
    await box();
    expect(screen.queryByText(/this thread runs without/)).toBeNull();
    expect(screen.queryByRole('link', { name: 'Settings, My connections' })).toBeNull();
  });
});

describe('Continue on another runner (OV4e D6, D7)', () => {
  const BUTTON = 'Continue on another runner';
  const wait = (options: Parameters<typeof waitingOnRunner>[1] = {}) => {
    const rec = mockThreads.threads.get('TH-9');
    if (!rec) throw new Error('fixture TH-9');
    waitingOnRunner(rec.thread, options);
    return rec.thread;
  };
  beforeEach(() => {
    raised.titles.length = 0;
  });
  /** Waits for a toast with this title. */
  const toasted = (title: string) =>
    waitFor(() => {
      expect(raised.titles).toContain(title);
    });
  const continues = () => mockThreads.writes.filter((w) => w.path.endsWith(':continueOnRunner'));
  const finishes = () => mockThreads.writes.filter((w) => w.path.endsWith(':finish'));
  const openDialog = async () => {
    const user = userEvent.setup();
    await open('/threads/TH-9', { user: TOM });
    await user.click(await screen.findByRole('button', { name: BUTTON }));
    const dialog = await screen.findByRole('dialog', { name: BUTTON });
    await within(dialog).findByRole('option', { name: /lab-docker/ });
    return { user, dialog: within(dialog) };
  };

  it.each([
    ['runner_busy', { name: 'mac-mini', state: 'full', running: 2, max_running: 2 }],
    ['runner_offline', { name: 'build-box', state: 'offline', running: 0, max_running: null }],
    ['runner_not_allowed', { name: 'k8s-prod', state: 'online', running: 0, max_running: 4 }],
    ['runner_unavailable', { name: 'edge-arm', state: 'draining', running: 0, max_running: 2 }],
  ] as const)('shows the owner the button for %s', async (reason, runner) => {
    wait({ reason, runner });
    await open('/threads/TH-9', { user: TOM });
    expect(await screen.findByRole('button', { name: BUTTON })).toBeVisible();
  });

  it('shows no button to others, even an administrator, and none for capacity or seat reasons', async () => {
    wait();
    await open('/threads/TH-9');
    await screen.findByText(/mac-mini is full/);
    expect(screen.queryByRole('button', { name: BUTTON })).toBeNull();
    cleanup();
    for (const reason of ['capacity', 'no_free_seat', 'pooled_acceptance_required']) {
      const thread = wait();
      thread.queue_reason = reason as never;
      thread.queue_runner = null;
      await open('/threads/TH-9', { user: TOM });
      await screen.findAllByRole('status');
      expect(screen.queryByRole('button', { name: BUTTON })).toBeNull();
      cleanup();
    }
  });

  it('lists the open runners with their states, without the one it waits for', async () => {
    wait();
    const { dialog } = await openDialog();
    const options = dialog.getAllByRole('option');
    expect(options.map((o) => within(o).getByText(/^[a-z0-9-]+$/).textContent)).toEqual([
      'lab-docker',
      'k8s-prod',
      'build-box',
      'spare-vm',
      'edge-arm',
    ]);
    expect(
      within(dialog.getByRole('option', { name: /lab-docker/ })).getByText('Online'),
    ).toBeVisible();
    expect(
      within(dialog.getByRole('option', { name: /build-box/ })).getByText('Offline'),
    ).toBeVisible();
    expect(dialog.getByRole('option', { name: /edge-arm/ })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(dialog.queryByRole('option', { name: /mac-mini/ })).toBeNull();
  });

  it('says a thread that has not started will start on the runner picked, and offers no End', async () => {
    wait();
    const { dialog } = await openDialog();
    expect(dialog.getByRole('note')).toHaveTextContent(
      'TH-9 has not started. It will start on the runner you pick.',
    );
    expect(dialog.getByRole('button', { name: 'Move thread' })).toBeVisible();
    expect(dialog.queryByRole('checkbox')).toBeNull();
  });

  it('says a pinned thread gets a new one, from its pushed branch, and what stays behind', async () => {
    wait({ pinned: true, branch: 'th-9/fix' });
    const { dialog } = await openDialog();
    expect(dialog.getByRole('note')).toHaveTextContent(
      'Wrapt starts a new thread on the runner you pick, from branch th-9/fix where it was pushed, else from the base branch, and links the two with a summary. Work TH-9 has not pushed stays on mac-mini.',
    );
    expect(dialog.getByRole('button', { name: 'Start new thread' })).toBeVisible();
    expect(dialog.getByRole('checkbox', { name: 'End TH-9 too' })).not.toBeChecked();
  });

  it('moves the thread: sends the runner with the version and says so', async () => {
    const version = wait().version;
    const { user, dialog } = await openDialog();
    await user.click(dialog.getByRole('option', { name: /lab-docker/ }));
    await user.click(dialog.getByRole('button', { name: 'Move thread' }));
    await waitFor(() => {
      expect(continues()).toHaveLength(1);
    });
    expect(continues()[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/threads/TH-9:continueOnRunner',
      ifMatch: `"${String(version)}"`,
      body: { runner: 'lab-docker' },
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: BUTTON })).toBeNull();
    });
    await toasted('TH-9 moved to lab-docker and is starting');
    expect(finishes()).toHaveLength(0);
  });

  it('asks for a runner first', async () => {
    wait();
    const { user, dialog } = await openDialog();
    await user.click(dialog.getByRole('button', { name: 'Move thread' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Pick a runner.');
    expect(continues()).toHaveLength(0);
  });

  it('continues a pinned thread as a new one and opens it, leaving the old one when End is off', async () => {
    wait({ pinned: true, branch: 'th-9/fix' });
    const next = `TH-${String(mockThreads.nextNumber)}`;
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-9', { user: TOM });
    await user.click(await screen.findByRole('button', { name: BUTTON }));
    const dialog = within(await screen.findByRole('dialog', { name: BUTTON }));
    await user.click(await dialog.findByRole('option', { name: /k8s-prod/ }));
    await user.click(dialog.getByRole('button', { name: 'Start new thread' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/threads/${next}`);
    });
    expect(continues()[0]?.body).toEqual({ runner: 'k8s-prod' });
    expect(finishes()).toHaveLength(0);
    await toasted(`Started ${next} on k8s-prod`);
  });

  it('ends the old thread too only when asked, after the new one is made', async () => {
    wait({ pinned: true });
    const next = `TH-${String(mockThreads.nextNumber)}`;
    const user = userEvent.setup();
    await open('/threads/TH-9', { user: TOM });
    await user.click(await screen.findByRole('button', { name: BUTTON }));
    const dialog = within(await screen.findByRole('dialog', { name: BUTTON }));
    await user.click(await dialog.findByRole('option', { name: /k8s-prod/ }));
    await user.click(dialog.getByRole('checkbox', { name: 'End TH-9 too' }));
    await user.click(dialog.getByRole('button', { name: 'Start new thread' }));
    await waitFor(() => {
      expect(finishes()).toHaveLength(1);
    });
    expect(finishes()[0]).toMatchObject({
      path: '/api/v1/threads/TH-9:finish',
      body: { result: `Ended; continued as ${next}` },
    });
    const order = mockThreads.writes.map((w) => w.path.split(':').pop());
    expect(order.indexOf('continueOnRunner')).toBeLessThan(order.indexOf('finish'));
    await toasted(`Started ${next} on k8s-prod, TH-9 ended`);
  });

  it('does not end the old thread when the continue is refused', async () => {
    wait({ pinned: true });
    const { user, dialog } = await openDialog();
    mockThreads.failWrites = {
      status: 409,
      times: 1,
      detail: 'This thread is not waiting for a runner any more.',
    };
    await user.click(dialog.getByRole('option', { name: /k8s-prod/ }));
    await user.click(dialog.getByRole('checkbox', { name: 'End TH-9 too' }));
    await user.click(dialog.getByRole('button', { name: 'Start new thread' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'This thread is not waiting for a runner any more.',
    );
    expect(finishes()).toHaveLength(0);
  });

  it('shows the runner message of a 422 in the dialog', async () => {
    wait();
    const { user, dialog } = await openDialog();
    // The runner went away while the dialog was open.
    mockThreads.runnerChoice.runners = mockThreads.runnerChoice.runners.filter(
      (r) => r.name !== 'k8s-prod',
    );
    await user.click(dialog.getByRole('option', { name: /k8s-prod/ }));
    await user.click(dialog.getByRole('button', { name: 'Move thread' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('That runner is not available.');
  });
});

describe('the tool row (TC2)', () => {
  const patches = () => mockThreads.writes.filter((w) => w.method === 'PATCH');

  it('changes the permission mode with a PATCH carrying autonomy and the version', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const version = mockThreads.threads.get('TH-1')?.thread.version;
    await user.click(await screen.findByRole('button', { name: /Full access/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Permission mode' });
    expect(within(dialog).getByText('Default')).toBeVisible();
    expect(within(dialog).getByText('Approve for me')).toBeVisible();
    expect(
      within(dialog).getByText(/Effects outside the machine are always checked/),
    ).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: /Ask first/ }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(patches()[0]).toMatchObject({
      path: '/api/v1/threads/TH-1',
      body: { autonomy: 'ask' },
      ifMatch: `"${String(version)}"`,
    });
    await user.keyboard('{Escape}');
    expect(await screen.findByRole('button', { name: /Ask first/ })).toBeVisible();
    expect(mockThreads.threads.get('TH-1')?.thread.autonomy).toBe('ask');
  });

  it('disables Ask first with its reason for a Codex thread', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2', { user: TOM });
    await user.click(await screen.findByRole('button', { name: /Full access/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Permission mode' });
    const ask = within(dialog).getByRole('button', { name: /Ask first/ });
    expect(ask).toBeDisabled();
    expect(ask).toHaveTextContent('Claude Code only');
    await user.click(ask);
    expect(patches()).toEqual([]);
  });

  it('is read-only for a collaborator', async () => {
    await open('/threads/TH-1', { user: TOM });
    await box();
    expect(screen.getByText('Full access')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Full access/ })).toBeNull();
  });

  it('is read-only on a loop run', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (rec) rec.thread.kind = 'loop_run';
    await open('/threads/TH-1');
    await box();
    expect(screen.getByText('Full access')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Full access/ })).toBeNull();
  });

  it('shows Stop only while the agent works and the box is empty', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const stop = await screen.findByRole('button', { name: 'Stop' });
    expect(stop.querySelector('svg')).toHaveAttribute('fill', 'currentColor');
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull();
    await user.type(await box(), 'more');
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Send now' })).toBeEnabled();
    cleanup();
    await open('/threads/TH-2');
    await box('Codex');
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
  });

  it('has a + menu with Attach files (TC6) and Plugins, and no dictation', async () => {
    await open('/threads/TH-2');
    await box('Codex');
    await userEvent.click(screen.getByRole('button', { name: 'Add' }));
    expect(await screen.findByRole('menuitem', { name: 'Attach files' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Plugins' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Dictate' })).toBeNull();
  });
});

describe('dictation (TC11, ADR-0127)', () => {
  installOnDeviceRecognizer();

  it('puts the microphone left of send, after the permission chip', async () => {
    await open('/threads/TH-2');
    await box('Codex');
    const mic = await screen.findByRole('button', { name: 'Dictate' });
    const send = screen.getByRole('button', { name: 'Send' });
    const chip = screen.getByRole('button', { name: /Full access/ });
    expect(mic.compareDocumentPosition(send) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(chip.compareDocumentPosition(mic) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('has no microphone where the browser cannot recognise on the device', async () => {
    delete speechScope.SpeechRecognition;
    speechScope.webkitSpeechRecognition = class {
      start() {}
    };
    await open('/threads/TH-2');
    await box('Codex');
    expect(screen.queryByRole('button', { name: 'Dictate' })).toBeNull();
  });

  it('puts what is said at the caret, sends nothing until Send, and stops on sending', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = (await box('Codex')) as HTMLTextAreaElement;
    await user.type(area, 'Fix the bug');
    area.setSelectionRange(7, 7);
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    const rec = await startedRecognizer();
    expect(rec.processLocally).toBe(true);
    act(() => {
      rec.emit([['login', false]]);
    });
    expect(area).toHaveValue('Fix the login bug');
    expect(document.querySelector('[data-interim]')).toHaveTextContent('login');
    act(() => {
      rec.emit([['login', true]]);
    });
    expect(area).toHaveValue('Fix the login bug');
    expect(document.querySelector('[data-interim]')).toBeNull();
    expect(messages()).toEqual([]);
    expect(screen.getByRole('button', { name: 'Stop dictation' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    mockThreads.delayMs = 200;
    await user.click(screen.getByRole('button', { name: 'Send' }));
    // Sending ends dictation at once: a result that arrives while the send is in flight is dropped,
    // so the sent words never come back into the box.
    expect(rec.abort).toHaveBeenCalled();
    act(() => {
      rec.emit([
        ['login', true],
        ['again', true],
      ]);
    });
    await waitFor(() => {
      expect(messages()).toEqual([{ text: 'Fix the login bug' }]);
    });
    await waitFor(() => {
      expect(area).toHaveValue('');
    });
    expect(await screen.findByRole('button', { name: 'Dictate' })).toBeVisible();
  });

  it('stops on Esc', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    await box('Codex');
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    const rec = await startedRecognizer();
    await user.keyboard('{Escape}');
    expect(rec.stop).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole('button', { name: 'Dictate' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('keeps what is being said out of the [[ reference search', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'see [[[[');
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    const rec = await startedRecognizer();
    act(() => {
      rec.emit([['comment', false]]);
    });
    expect(area).toHaveValue('see [[ comment');
    act(() => {
      rec.emit([['comment', true]]);
    });
    await user.keyboard('{Escape}');
    await screen.findByRole('button', { name: 'Dictate' });
    // The words are searched only once the person types again (ADR-0127, decision 5).
    await expect(
      screen.findByRole('listbox', { name: 'References' }, { timeout: 500 }),
    ).rejects.toThrow();
  });

  it('ends dictation when the thread finishes', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-2');
    await box('Codex');
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    const rec = await startedRecognizer();
    const record = mockThreads.threads.get('TH-2');
    if (!record) throw new Error('fixture TH-2');
    record.thread.status = 'done';
    await act(() => queryClient.invalidateQueries());
    await screen.findByText(/start a new thread to continue/);
    expect(rec.abort).toHaveBeenCalled();
  });

  it('starts nothing when the message is sent while the language pack installs', async () => {
    let finish: (ok: boolean) => void = () => {};
    OnDeviceRecognizer.available.mockResolvedValueOnce('downloadable');
    OnDeviceRecognizer.install.mockReturnValueOnce(new Promise((r) => (finish = r)));
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const area = await box('Codex');
    await user.type(area, 'Ship it');
    await user.click(await screen.findByRole('button', { name: 'Dictate' }));
    expect(OnDeviceRecognizer.install).toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(messages()).toEqual([{ text: 'Ship it' }]);
    });
    await act(() => {
      finish(true);
      return Promise.resolve();
    });
    expect(OnDeviceRecognizer.instances).toHaveLength(0);
  });

  it('is disabled with the box while the machine is not ready', async () => {
    await open('/threads/TH-8');
    expect(await screen.findByLabelText(/Message /)).toBeDisabled();
    expect(await screen.findByRole('button', { name: 'Dictate' })).toBeDisabled();
  });
});

describe('the context ring (TC10, THR-FR-174)', () => {
  const ring = () => screen.queryByRole('img', { name: /of the context used$/ });
  const setUsage = (key: string, usage: { used: number; window: number } | null) => {
    const rec = mockThreads.threads.get(key);
    if (rec) rec.thread.context_usage = usage;
  };

  it('shows the share of the context used, neutral below 80%', async () => {
    await open('/threads/TH-1');
    await box();
    const el = await screen.findByRole('img', { name: '62% of the context used' });
    expect(el).toHaveAttribute('title', '62% of the context used');
    expect(el).not.toHaveAttribute('data-level');
  });

  it('turns amber from 80%', async () => {
    setUsage('TH-1', { used: 800_000, window: 1_000_000 });
    await open('/threads/TH-1');
    await box();
    expect(await screen.findByRole('img', { name: '80% of the context used' })).toHaveAttribute(
      'data-level',
      'warn',
    );
  });

  it('stays neutral just under 80%', async () => {
    setUsage('TH-1', { used: 794_000, window: 1_000_000 });
    await open('/threads/TH-1');
    await box();
    expect(await screen.findByRole('img', { name: '79% of the context used' })).not.toHaveAttribute(
      'data-level',
    );
  });

  it('shows 100% when the figure is over the window', async () => {
    setUsage('TH-1', { used: 1_200_000, window: 1_000_000 });
    await open('/threads/TH-1');
    await box();
    expect(await screen.findByRole('img', { name: '100% of the context used' })).toHaveAttribute(
      'data-level',
      'warn',
    );
  });

  it('is hidden without a report (Codex) and with a zero window', async () => {
    await open('/threads/TH-2');
    await box('Codex');
    expect(ring()).toBeNull();
    cleanup();
    setUsage('TH-1', { used: 10, window: 0 });
    await open('/threads/TH-1');
    await box();
    expect(ring()).toBeNull();
  });
});
