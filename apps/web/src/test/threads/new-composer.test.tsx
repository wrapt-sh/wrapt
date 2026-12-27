import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { clearClientState } from '@/data/session';
import { mockThreads } from '@/mocks/threads';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { open, server, setupThreadsWorld } from './harness';
import {
  installOnDeviceRecognizer,
  OnDeviceRecognizer,
  speechScope,
  startedRecognizer,
} from './on-device-recognizer';

/*
 * The new-thread composer at /threads (threads-composer TC3, THR-FR-01, THR-FR-21): the box, Enter
 * to send, the queue note, what is sent, and the failures. The chips' own tests are in
 * new-composer-chips.test.tsx; dictation (TC11) is at the end.
 */
setupThreadsWorld();

const asProject = (slug: string, name: string): void => {
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [{ id: `p-${slug}`, slug, name, role: 'member', modules: [] }],
  });
};
beforeEach(() => {
  asProject('default', 'Default');
});
afterEach(async () => {
  server.resetHandlers();
  // The draft lives for the session, and a send keeps its choices; a sign-out empties it (a clear
  // hook), so each test starts clean.
  await clearClientState();
  resetProjects();
});

const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' });
const send = () => screen.getByRole('button', { name: 'Send' });
const posts = () =>
  mockThreads.writes.filter((w) => w.method === 'POST' && w.path === '/api/v1/threads');

describe('the composer at /threads', () => {
  it('shows the composer, focused, and does not hand over to an open thread', async () => {
    const { router } = await open('/threads');
    const box = await composer();
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    expect(box).toHaveAttribute('rows', '3');
    expect(box).toHaveAttribute(
      'placeholder',
      expect.stringMatching(/^Ask anything\. \[\[ to mention a task, note, (meeting )?or company$/),
    );
    expect(send()).toBeDisabled();
    expect(send()).toHaveAttribute('title', 'Send (Enter)');
    expect(router.state.location.pathname).toBe('/threads');
  });

  it('shows the linked task as a tag with its title, and Remove task takes it off', async () => {
    const user = userEvent.setup();
    await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    expect(screen.getByText('T-1')).toBeVisible();
    expect(await composer()).toHaveAttribute(
      'placeholder',
      'Add details for T-1, or send to start from the task',
    );
    await user.click(screen.getByRole('button', { name: 'Remove task' }));
    expect(screen.queryByText('T-1')).toBeNull();
    expect(send()).toBeDisabled();
  });

  it('removes ?task= from the URL once it is linked', async () => {
    const { router } = await open('/threads?task=T-1&title=Quality%20Check');
    expect(await screen.findByText('Quality Check')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(screen.getByText('T-1')).toBeVisible();
  });
});

describe('sending', () => {
  it('sends only what the person changed: the message and the project', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Check the links{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({ message: 'Check the links', project: 'default' });
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
  });

  it('sends the Send button the same way', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Click it');
    await user.click(send());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'Click it' });
  });

  it('starts from a task with no text: "Work on [[T-1]]." titled after the task', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({
      message: 'Work on [[T-1]].',
      title: 'Prepare the product demo',
      task: 'T-1',
      project: 'default',
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    const key = router.state.location.pathname.split('/').pop() ?? '';
    expect(mockThreads.threads.get(key)?.thread.title).toBe('Prepare the product demo');
  });

  // D2: a task-only send is titled after the task, so it waits for the task's read to name it.
  it('waits for the task’s title before a task-only send', async () => {
    let release = (): void => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/tasks/:key', async () => {
        await gate;
        return undefined;
      }),
    );
    const user = userEvent.setup();
    try {
      await open('/threads?task=T-1');
      expect(await screen.findByText('T-1')).toBeVisible();
      expect(send()).toBeDisabled();
      await user.click(await composer());
      await user.keyboard('{Enter}');
      expect(posts()).toHaveLength(0);
    } finally {
      release();
    }
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({
      message: 'Work on [[T-1]].',
      title: 'Prepare the product demo',
      task: 'T-1',
    });
  });

  it('sends a task-only thread without a title when the task’s read fails', async () => {
    server.use(
      http.get('/api/v1/tasks/:key', () =>
        HttpResponse.json(
          { type: 'about:blank', title: 'Unavailable', status: 503, code: 'internal' },
          { status: 503 },
        ),
      ),
    );
    const user = userEvent.setup();
    await open('/threads?task=T-1');
    expect(await screen.findByText('T-1')).toBeVisible();
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'Work on [[T-1]].', task: 'T-1' });
    expect(posts()[0]?.body).not.toHaveProperty('title');
  });

  it('keeps the text typed with a task, and sends both', async () => {
    const user = userEvent.setup();
    await open('/threads?task=T-205&title=Quality%20Check');
    await user.type(await composer(), 'Start with the CI step{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({
      message: 'Start with the CI step',
      task: 'T-205',
      project: 'default',
    });
  });

  it('sends the slug of another current project, never an id', async () => {
    asProject('halcyon', 'Halcyon');
    const user = userEvent.setup();
    await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await user.click(send());
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ project: 'halcyon' });
    expect(posts()[0]?.body).not.toHaveProperty('repos');
  });

  it('navigates to the new thread, stores the message as its first one and empties the draft', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Check the links{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
    const key = router.state.location.pathname.split('/').pop() ?? '';
    const rec = mockThreads.threads.get(key);
    expect(rec?.thread.title).toBe('Check the links');
    expect(rec?.thread.goal).toBe('Check the links');
    expect(rec?.thread.project?.name).toBe('Acme');
    expect(rec?.events.find((e) => e.kind === 'message.user')?.data).toMatchObject({
      text: 'Check the links',
    });
    expect(router.state.location.search).toEqual({});
    await act(async () => {
      await router.navigate({ to: '/threads' });
    });
    expect(await composer()).toHaveValue('');
  });

  it('creates one thread for a double Enter', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const before = mockThreads.threads.size;
    await user.type(await composer(), 'Once only{Enter}{Enter}');
    await waitFor(() => {
      expect(mockThreads.threads.size).toBe(before + 1);
    });
    const keys = posts().map((p) => p.idempotencyKey);
    expect(new Set(keys).size).toBe(1);
  });

  it('keeps the key after a lost response, so the retry creates no second thread', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Retry me');
    const before = mockThreads.threads.size;
    mockThreads.dropResponses = 1;
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toBeVisible();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(mockThreads.threads.size).toBe(before + 1);
    });
    const sent = posts();
    expect(sent).toHaveLength(2);
    expect(sent[1]?.idempotencyKey).toBe(sent[0]?.idempotencyKey);
  });

  // The server stores a refusal for its key and body (ADR-0004): the same key would only replay it.
  it.each([
    [403, 'forbidden', 'agents_frozen'],
    [409, 'conflict', 'runner_unconfigured'],
  ] as const)(
    'sends a new key after a refusal the server stored (%i %s)',
    async (status, code, reason) => {
      const user = userEvent.setup();
      await open('/threads');
      await user.type(await composer(), 'Refused once');
      const before = mockThreads.threads.size;
      mockThreads.failWrites = { status, times: 1, code, reason, detail: 'Not now.' };
      await user.keyboard('{Enter}');
      expect(await screen.findByRole('alert')).toBeVisible();
      await user.keyboard('{Enter}');
      await waitFor(() => {
        expect(mockThreads.threads.size).toBe(before + 1);
      });
      const sent = posts();
      expect(sent).toHaveLength(2);
      expect(sent[1]?.idempotencyKey).not.toBe(sent[0]?.idempotencyKey);
    },
  );

  it('makes Admin > Runners a link when no runner is configured', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'No runner yet');
    mockThreads.failWrites = {
      status: 409,
      times: 1,
      code: 'conflict',
      reason: 'runner_unconfigured',
      detail: 'no runner is configured; choose one in Admin > Runners',
    };
    await user.keyboard('{Enter}');
    const alert = await screen.findByRole('alert');
    const link = within(alert).getByRole('link', { name: 'Admin > Runners' });
    expect(link).toHaveAttribute('href', '/admin/threads.runners');
  });

  it.each([
    [409, 'idempotency_in_progress'],
    [429, 'rate_limited'],
    [503, 'internal'],
  ] as const)('keeps the key after a %i %s: the request may still run', async (status, code) => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Still running');
    mockThreads.failWrites = { status, times: 1, code, detail: 'Retry shortly.' };
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toBeVisible();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(posts()[1]?.idempotencyKey).toBe(posts()[0]?.idempotencyKey);
  });

  it('sends a new key when the message was edited after a failure', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'First');
    mockThreads.dropResponses = 1;
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toBeVisible();
    await user.type(await composer(), ' changed{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(posts()[1]?.idempotencyKey).not.toBe(posts()[0]?.idempotencyKey);
  });

  it('does not send on Shift+Enter: it breaks the line', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const box = await composer();
    await user.type(box, 'one{Shift>}{Enter}{/Shift}two');
    expect(box).toHaveValue('one\ntwo');
    expect(posts()).toHaveLength(0);
  });

  it('does not send while composing with an IME', async () => {
    await open('/threads');
    const box = await composer();
    fireEvent.change(box, { target: { value: 'にほん' } });
    fireEvent.keyDown(box, { key: 'Enter', isComposing: true });
    expect(posts()).toHaveLength(0);
  });

  it('does not send an empty or blank message', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const box = await composer();
    await user.type(box, '   {Enter}');
    expect(posts()).toHaveLength(0);
    expect(send()).toBeDisabled();
  });
});

describe('the draft', () => {
  it('survives navigating away and back', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Half written');
    await act(async () => {
      await router.navigate({ to: '/threads/$key', params: { key: 'TH-1' } });
    });
    expect(await screen.findByLabelText(/^Message /)).not.toHaveAttribute(
      'aria-label',
      'Message for a new thread',
    );
    await act(async () => {
      await router.navigate({ to: '/threads' });
    });
    expect(await composer()).toHaveValue('Half written');
  });
});

describe('the queue note', () => {
  // Busy, not missing: cooling accounts still queue, while none at all is refused (OS5b-1).
  const busy = () => {
    for (const b of mockThreads.buckets.values())
      if (b.label.startsWith('claude')) b.status = 'cooling';
  };

  it('says nothing while a seat is free', async () => {
    await open('/threads');
    await composer();
    expect(
      screen.queryByText(/machines are busy|No Claude Code account|shared Claude Code|is full/),
    ).toBeNull();
  });

  it.each([
    ['capacity', 'All machines are busy; the thread starts when one frees up.'],
    [
      'no_free_seat',
      'No Claude Code account is free right now; the thread starts when one frees up.',
    ],
    [
      'pooled_acceptance_required',
      'Only shared Claude Code accounts are set up, and no admin has accepted shared logins yet.',
    ],
    ['runner_busy', 'The runner is full; the thread will start when a slot frees.'],
  ] as const)('says why the thread would queue: %s', async (reason, sentence) => {
    busy();
    mockThreads.queueReason = reason;
    await open('/threads');
    expect((await screen.findByText(sentence)).closest('[role="status"]')).not.toBeNull();
  });

  it("follows the selected OpenCode model's own accounts (OS5c-1 D3c)", async () => {
    // The fixtures hold a free Anthropic API key; an OpenAI one is added, cooling down.
    const codex = [...mockThreads.buckets.values()].find((b) => b.provider === 'openai');
    if (codex)
      mockThreads.buckets.set('openai-api-cooling', {
        ...structuredClone(codex),
        id: 'openai-api-cooling',
        label: 'openai-api-01',
        provider: 'openai_api',
        status: 'cooling',
      });
    mockThreads.queueReason = 'no_free_seat';
    const user = userEvent.setup();
    await open('/threads');
    await composer();
    await user.click(await screen.findByTitle('Agent, model and reasoning'));
    const pop = within(await screen.findByRole('dialog', { name: 'Agent, model and reasoning' }));
    await user.click(pop.getByRole('tab', { name: 'OpenCode' }));
    // Each model names its vendor, whose API key runs it (mockup `modelPop`).
    expect(pop.getByRole('option', { name: /Opus 5\.5/ })).toHaveTextContent('Anthropic');
    expect(pop.getByRole('option', { name: /GPT-6\.1 Sol/ })).toHaveTextContent('OpenAI');
    await user.click(pop.getByRole('option', { name: /GPT-6\.1 Sol/ }));
    const sentence = 'No OpenCode account is free right now; the thread starts when one frees up.';
    expect((await screen.findByText(sentence)).closest('[role="status"]')).not.toBeNull();
    await user.click(await screen.findByTitle('Agent, model and reasoning'));
    const again = within(await screen.findByRole('dialog', { name: 'Agent, model and reasoning' }));
    await user.click(again.getByRole('option', { name: /Opus 5\.5/ }));
    await waitFor(() => {
      expect(screen.queryByText(sentence)).toBeNull();
    });
  });

  it('says the thread will wait for a full runner', async () => {
    mockThreads.runnerChoice.instanceDefault = { name: 'mac-mini', state: 'full', allowed: true };
    await open('/threads');
    const line = await screen.findByText(
      'mac-mini is full (2/2); the thread will start when a slot frees.',
    );
    expect(line.closest('[role="status"]')).not.toBeNull();
  });
});

describe('failures', () => {
  it('shows a refused start (agents paused) as a line, and keeps the message', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Try me');
    mockThreads.failWrites = { status: 503, times: 1, detail: 'Agents are paused for now.' };
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('Agents are paused for now.');
    expect(await composer()).toHaveValue('Try me');
  });

  it('shows a field error that names no chip under the box', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.click(await composer());
    await user.paste('x'.repeat(20_001));
    await user.keyboard('{Enter}');
    expect(await screen.findByText('Use 1 to 20,000 characters.')).toHaveAttribute('role', 'alert');
    expect(await composer()).toHaveValue('x'.repeat(20_001));
  });

  it('shows an unavailable task under the box', async () => {
    const user = userEvent.setup();
    await open('/threads?task=T-9999');
    await user.type(await composer(), 'Go{Enter}');
    expect(await screen.findByText('That task is not available.')).toBeVisible();
  });
});

describe('dictation (TC11, ADR-0127)', () => {
  installOnDeviceRecognizer();
  const mic = () => screen.findByRole('button', { name: 'Dictate' });

  it('puts the microphone after the model chip, just left of send, as the mockup does', async () => {
    await open('/threads');
    await composer();
    const button = await mic();
    const model = screen.getByTitle('Agent, model and reasoning');
    expect(model.compareDocumentPosition(button) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(button.nextElementSibling).toBe(send());
  });

  it('has no microphone where the browser cannot recognise on the device', async () => {
    delete speechScope.SpeechRecognition;
    speechScope.webkitSpeechRecognition = class {
      start() {}
    };
    await open('/threads');
    await composer();
    expect(screen.queryByRole('button', { name: 'Dictate' })).toBeNull();
  });

  it('puts what is said at the caret, greyed while recognised, and sends it only on Send', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    const area = (await composer()) as HTMLTextAreaElement;
    await user.type(area, 'Fix the bug');
    area.setSelectionRange(7, 7);
    await user.click(await mic());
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
    expect(document.querySelector('[data-interim]')).toBeNull();
    expect(posts()).toEqual([]);
    expect(screen.getByRole('button', { name: 'Stop dictation' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    mockThreads.delayMs = 200;
    await user.click(send());
    // Sending ends dictation at once: a result that arrives while the thread starts is dropped.
    expect(rec.abort).toHaveBeenCalled();
    act(() => {
      rec.emit([
        ['login', true],
        ['again', true],
      ]);
    });
    expect(area).toHaveValue('Fix the login bug');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toMatchObject({ message: 'Fix the login bug' });
    // Let the start finish: its success empties the draft, which must not happen in a later test.
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
  });

  it('stops on Esc', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await composer();
    await user.click(await mic());
    const rec = await startedRecognizer();
    await user.keyboard('{Escape}');
    expect(rec.stop).toHaveBeenCalledTimes(1);
    expect(await mic()).toHaveAttribute('aria-pressed', 'false');
  });

  it('keeps what is being said out of the [[ reference search', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const area = await composer();
    await user.type(area, 'see [[[[');
    await user.click(await mic());
    const rec = await startedRecognizer();
    act(() => {
      rec.emit([['comment', false]]);
    });
    expect(area).toHaveValue('see [[ comment');
    act(() => {
      rec.emit([['comment', true]]);
    });
    await user.keyboard('{Escape}');
    await mic();
    // The words are searched only once the person types again (ADR-0127, decision 5).
    await expect(
      screen.findByRole('listbox', { name: 'References' }, { timeout: 500 }),
    ).rejects.toThrow();
  });

  it('keeps the greyed words on the box text when the task tag comes or goes', async () => {
    const user = userEvent.setup();
    await open('/threads?task=T-1');
    const area = await composer();
    await user.click(await mic());
    const rec = await startedRecognizer();
    act(() => {
      rec.emit([['details', false]]);
    });
    const ghost = document.querySelector('[data-interim]')?.parentElement;
    if (!ghost) throw new Error('no overlay');
    // The overlay is placed from the textarea's offset in their shared positioned parent: that
    // parent must not hold the tag row, whose height would otherwise shift the textarea under it.
    const shared = area.parentElement;
    expect(ghost.parentElement).toBe(shared);
    expect(shared).toHaveClass('relative');
    expect(shared).not.toContainElement(screen.getByRole('button', { name: 'Remove task' }));
  });

  it('ends dictation and keeps its last words when the start waits for a runner', async () => {
    mockThreads.runnerChoice.instanceDefault = {
      name: 'edge-arm',
      state: 'draining',
      allowed: true,
    };
    const user = userEvent.setup();
    await open('/threads');
    const area = await composer();
    await user.type(area, 'Check the');
    await user.click(await mic());
    const rec = await startedRecognizer();
    // As a browser does, stopping delivers the final words, then ends.
    rec.stop.mockImplementation(() => {
      rec.emit([['links', true]]);
      rec.onend?.();
    });
    act(() => {
      rec.emit([['links', false]]);
    });
    await user.click(send());
    expect(await screen.findByText('Pick a runner.')).toBeVisible();
    expect(posts()).toHaveLength(0);
    expect(rec.abort).not.toHaveBeenCalled();
    expect(rec.stop).toHaveBeenCalledTimes(1);
    expect(area).toHaveValue('Check the links');
    expect(document.querySelector('[data-interim]')).toBeNull();
  });

  it('is off while the thread is being started', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    const area = await composer();
    await user.type(area, 'Ship it');
    mockThreads.delayMs = 300;
    await user.click(send());
    // Still the new-thread composer, the only one on screen: the start is in flight.
    expect(router.state.location.pathname).toBe('/threads');
    expect(screen.getByRole('button', { name: 'Dictate' })).toBeDisabled();
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/threads\/TH-\d+$/);
    });
  });

  it('starts nothing when the message is sent while the language pack installs', async () => {
    let finish: (ok: boolean) => void = () => {};
    OnDeviceRecognizer.available.mockResolvedValueOnce('downloadable');
    OnDeviceRecognizer.install.mockReturnValueOnce(new Promise((r) => (finish = r)));
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'Ship it');
    await user.click(await mic());
    expect(OnDeviceRecognizer.install).toHaveBeenCalled();
    // The start is refused, so the composer stays with the message, and the install then succeeds.
    mockThreads.failWrites = { status: 503, times: 1, detail: 'Agents are paused for now.' };
    await user.click(send());
    expect(await screen.findByRole('alert')).toHaveTextContent('Agents are paused for now.');
    await act(() => {
      finish(true);
      return Promise.resolve();
    });
    expect(OnDeviceRecognizer.instances).toHaveLength(0);
    expect(await composer()).toHaveValue('Ship it');
  });
});
