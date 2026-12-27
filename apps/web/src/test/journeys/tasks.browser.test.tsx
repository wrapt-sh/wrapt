import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent as nativeUserEvent } from 'vitest/browser';
import { startMockWorker, worker } from '@/mocks/browser';
import { commitChange, subscribedTopics } from '@/mocks/realtime';
import { mockFiles } from '@/mocks/files';
import {
  mockTasks,
  openTasks,
  seedTaskRows,
  startTasksRealtime,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

// The shell fixture uses Mac shortcuts, but the real editor uses Chromium's native Mod key.
const editorMod = /Mac|iP(hone|[oa]d)/.test(navigator.platform) ? 'Meta' : 'Control';

describe('WK1c grouping and attachments', { timeout: 30_000 }, () => {
  it('@TSK-FR-31 repeated label rows have distinct ids and keyboard navigation follows the stream', async () => {
    seedTaskRows(2, { labels: [] });
    const first = mockTasks.items.get('T-1');
    const second = mockTasks.items.get('T-2');
    if (!first || !second) throw new Error('Missing tasks');
    first.labels = ['alpha', 'Beta'].map((name) => ({ id: name, name, color: '' }));
    second.labels = ['Beta', 'Customer success'].map((name) => ({ id: name, name, color: '' }));
    await openTasks('/tasks?view=list&group=label&order=manual', client);
    const grid = await screen.findByRole('grid', { name: 'Tasks' }, { timeout: 15_000 });
    await waitFor(() => {
      expect(within(grid).getAllByRole('link', { name: 'Task 1' })).toHaveLength(2);
    });
    expect(document.getElementById('task-list-alpha:T-1')).toBeInTheDocument();
    expect(document.getElementById('task-list-Beta:T-1')).toBeInTheDocument();
    expect(document.getElementById('task-list-Customer%20success:T-2')).toBeInTheDocument();
    const user = userEvent.setup();
    document.getElementById('task-list-alpha:T-1')?.focus();
    await user.keyboard('{ArrowDown}');
    expect(document.activeElement?.id).toBe('task-list-Beta:T-1');
    expect(grid.querySelectorAll('[aria-selected="true"]')).toHaveLength(1);
    expect(grid.querySelectorAll('[data-highlighted="true"]')).toHaveLength(1);
    expect(document.activeElement).toHaveAttribute('aria-selected', 'true');
    await user.keyboard('{ArrowDown}');
    expect(document.activeElement?.id).toBe('task-list-Beta:T-2');
    expect(screen.queryByRole('button', { name: 'Move T-1' })).toBeNull();
    await user.keyboard(' ');
    expect(await screen.findByRole('dialog')).toHaveTextContent('T-2');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(document.activeElement?.id).toBe('task-list-Beta:T-2');
    });
  });
  it('@TSK-FR-40 uploads an image in the drawer, renders it inline, and reloads it on the full page with a fresh client', async () => {
    seedTaskRows(1);
    const user = userEvent.setup();
    const opened = await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' }, { timeout: 15_000 });
    const attachments = await within(drawer).findByRole('group', { name: 'Attachments' });
    expect(within(attachments).getByLabelText('Attach files')).toHaveAttribute('type', 'file');
    const picker = await screen.findByLabelText('Attach files', undefined, { timeout: 15_000 });
    const bytes = Uint8Array.from(
      atob(
        'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=',
      ),
      (char) => char.charCodeAt(0),
    );
    await user.upload(picker, new File([bytes], 'onboarding.png', { type: 'image/png' }));
    const image = await screen.findByRole('img', { name: 'onboarding.png' }, { timeout: 15_000 });
    await waitFor(() => {
      expect((image as HTMLImageElement).naturalWidth).toBe(1);
    });
    const file = [...mockFiles.items.values()].find((item) => item.filename === 'onboarding.png');
    expect(file?.status).toBe('ready');
    // The server's memory survives; the app, query cache and write ledger are rebuilt.
    const tasks = structuredClone(mockTasks.items);
    const files = structuredClone(mockFiles.items);
    const content = structuredClone(mockFiles.content);
    opened.unmount();
    stopTasksWorld();
    client = tasksWorld();
    mockTasks.items = tasks;
    for (const [id, meta] of files) mockFiles.items.set(id, meta);
    for (const [id, data] of content) mockFiles.content.set(id, data);
    await openTasks('/tasks/T-1', client, true);
    const reloaded = await screen.findByRole(
      'img',
      { name: 'onboarding.png' },
      { timeout: 15_000 },
    );
    await waitFor(() => {
      expect((reloaded as HTMLImageElement).naturalWidth).toBe(1);
    });
    expect(screen.getByRole('link', { name: 'Download onboarding.png' })).toHaveAttribute(
      'href',
      `/api/v1/files/${file?.id ?? ''}/content`,
    );
    await user.click(screen.getByRole('button', { name: 'Remove onboarding.png' }));
    const removal = await screen.findByRole('dialog', { name: 'Remove onboarding.png?' });
    await user.click(within(removal).getByRole('button', { name: 'Remove file' }));
    await waitFor(() => {
      expect(screen.queryByRole('img', { name: 'onboarding.png' })).toBeNull();
      expect(screen.queryByRole('link', { name: 'Download onboarding.png' })).toBeNull();
    });
    // The attachment leaves the UI as soon as the removal starts; the mock server records the
    // delete when the request lands, which can be later on a slow runner.
    await waitFor(() => {
      expect(mockFiles.items.get(file?.id ?? '')?.status).toBe('deleted');
    });
  });
  it('@TSK-FR-50 shows the pull requests of a task and links one by URL', async () => {
    seedTaskRows(1);
    mockTasks.codeLinks.set('T-1', [
      {
        id: 'journey-pr',
        kind: 'pr',
        provider: 'github',
        repository: { id: 1, full_name: 'acme-example/app' },
        number: 43,
        branch: null,
        url: 'https://github.com/acme-example/app/pull/43',
        title: 'Draft the receipts email',
        state: 'draft',
        closing: true,
        source: 'api',
        author: { login: 'sam-example', user: null },
        created_at: '2026-10-24T10:00:00Z',
        updated_at: '2026-10-24T10:00:00Z',
      },
    ]);
    const user = userEvent.setup();
    await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' }, { timeout: 15_000 });
    const section = await within(drawer).findByRole('region', { name: 'Pull requests' });
    expect(await within(section).findByText('acme-example/app#43')).toBeVisible();
    expect(within(section).getByText('Draft')).toBeVisible();
    await user.click(within(drawer).getByRole('button', { name: 'Add link' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Link pull request' }));
    await user.type(
      within(section).getByRole('textbox', { name: 'Pull request URL' }),
      'https://github.com/acme-example/app/pull/42{Enter}',
    );
    expect(await within(section).findByText('acme-example/app#42')).toBeVisible();
    expect(within(section).getByText('Show invitation expiry')).toBeVisible();
  });
  it('@TSK-FR-40 omits the entire attachments region when files are unavailable', async () => {
    seedTaskRows(1);
    mockTasks.files.unavailable = true;
    await openTasks('/tasks/T-1', client, true);
    await screen.findByRole('button', { name: 'Edit description' }, { timeout: 15_000 });
    expect(document.getElementById('attachments')).toBeNull();
    expect(screen.queryByLabelText('Attach files')).toBeNull();
  });
  it('@TSK-FR-40 refetches attachments on an entity-only realtime change without a task version bump', async () => {
    seedTaskRows(1);
    startTasksRealtime();
    await openTasks('/tasks/T-1', client, true);
    await screen.findByLabelText('Attach files', undefined, { timeout: 15_000 });
    await waitFor(() => {
      expect(subscribedTopics()).toContain('entity:T-1');
    });
    const id = crypto.randomUUID();
    mockFiles.items.set(id, {
      id,
      owner_ref: 'T-1',
      purpose: 'attachment',
      filename: 'team-brief.txt',
      content_type: 'text/plain',
      size_bytes: 5,
      sha256: null,
      status: 'ready',
      legal_hold: false,
      created_at: new Date().toISOString(),
      created_by: mockTasks.items.get('T-1')?.created_by.user_id ?? '',
      agent_ref: null,
      content_url: `/api/v1/files/${id}/content`,
    });
    act(() => {
      commitChange(['entity:T-1'], {
        ref: 'T-1',
        op: 'updated',
        event_type: 'files.file.uploaded',
      });
    });
    await screen.findByRole('link', { name: 'Download team-brief.txt' }, { timeout: 15_000 });
    const file = mockFiles.items.get(id);
    if (!file) throw new Error('Missing attachment');
    file.status = 'deleted';
    act(() => {
      commitChange(['entity:T-1'], { ref: 'T-1', op: 'updated', event_type: 'files.file.removed' });
    });
    await waitFor(() => {
      expect(screen.queryByRole('link', { name: 'Download team-brief.txt' })).toBeNull();
    });
  });
});

beforeAll(async () => {
  await startMockWorker();
});
afterAll(() => worker.stop());
afterEach(() => {
  vi.restoreAllMocks();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('Tasks board moves (B2)', { timeout: 30_000 }, () => {
  it.each(['board', 'list'] as const)(
    '@TSK-FR-37 the whole %s surface peeks its task over the board',
    async (view) => {
      seedTaskRows(2);
      const { router } = await openTasks(`/tasks?view=${view}&type=dev&order=manual`, client, true);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      const surface = document.querySelector<HTMLElement>('[data-task-key="T-1"]');
      if (!surface) throw new Error('Missing task surface');
      await nativeUserEvent.click(surface, { position: { x: 3, y: 3 } });
      await waitFor(
        () => {
          expect(router.state.location.pathname).toBe('/tasks');
          expect(router.state.location.search.peek).toBe('T-1');
          expect(router.state.location.search).toMatchObject({ type: 'dev', order: 'manual' });
        },
        { timeout: 15_000 },
      );
      const drawer = await screen.findByRole('dialog', { name: 'Task 1' }, { timeout: 15_000 });
      const title = await within(drawer).findByRole('heading', { name: 'Task 1' });
      await waitFor(() => expect(title).toHaveFocus());
      act(() => {
        router.history.back();
      });
      await waitFor(() => expect(drawer).not.toBeInTheDocument());
      await waitFor(() => expect(document.getElementById(`task-${view}-todo:T-1`)).toHaveFocus());
    },
  );
  const rightClickAt = (element: Element) => {
    const rect = element.getBoundingClientRect();
    return new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      clientX: rect.left + 4,
      clientY: rect.top + 4,
    });
  };
  it('@TSK-FR-37 cards and rows darken on hover, show no pointer or Actions button, and open the context menu', async () => {
    seedTaskRows(3);
    const { router } = await openTasks('/tasks', client);
    const link = await screen.findByRole('link', { name: 'Task 2' }, { timeout: 15_000 });
    const card = document.querySelector<HTMLElement>('[data-kanban-item="todo:T-2"]');
    if (!card) throw new Error('Missing card');
    expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    expect(getComputedStyle(link).cursor).not.toBe('pointer');
    expect(getComputedStyle(link).textDecorationLine).toBe('none');
    await nativeUserEvent.hover(document.body, { position: { x: 1, y: 1 } });
    const resting = getComputedStyle(card).backgroundColor;
    await nativeUserEvent.hover(link);
    expect(getComputedStyle(card).backgroundColor).not.toBe(resting);
    expect(getComputedStyle(link).textDecorationLine).toBe('none');
    link.dispatchEvent(rightClickAt(link));
    expect(await screen.findByRole('menu')).toBeInTheDocument();
    await nativeUserEvent.keyboard('{Escape}');
    await act(() => router.navigate({ to: '/tasks', search: { view: 'list' } }));
    const rowLink = await screen.findByRole('link', { name: 'Task 2' }, { timeout: 15_000 });
    const row = document.querySelector<HTMLElement>('[data-task-key="T-2"]');
    if (!row) throw new Error('Missing row');
    expect(screen.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    expect(getComputedStyle(rowLink).cursor).not.toBe('pointer');
    await nativeUserEvent.hover(document.body, { position: { x: 1, y: 1 } });
    const restingRow = getComputedStyle(row).backgroundColor;
    await nativeUserEvent.hover(rowLink);
    expect(getComputedStyle(row).backgroundColor).not.toBe(restingRow);
    rowLink.dispatchEvent(rightClickAt(rowLink));
    expect(await screen.findByRole('menu')).toBeInTheDocument();
  });
  it('@TSK-FR-12 pointer drop changes status optimistically and sends no anchors under priority order', async () => {
    seedTaskRows(3);
    mockTasks.delayMs = 500;
    await openTasks('/tasks', client);
    const source = await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    const target = screen.getByRole('region', { name: 'In progress' });
    const from = source.getBoundingClientRect();
    const to = target.getBoundingClientRect();
    const user = userEvent.setup();
    await user.pointer([
      {
        target: source,
        keys: '[MouseLeft>]',
        coords: { clientX: from.x + 5, clientY: from.y + 5 },
      },
      { target: source, coords: { clientX: from.x + 12, clientY: from.y + 12 } },
      { target, coords: { clientX: to.x + 40, clientY: to.y + 80 } },
      { keys: '[/MouseLeft]' },
    ]);
    await waitFor(() => expect(within(target).getByText('T-1')).toBeVisible(), { timeout: 15_000 });
    expect(mockTasks.items.get('T-1')?.status).toBe('todo');
    await waitFor(
      () => {
        expect(mockTasks.writes).toHaveLength(1);
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.writes[0]?.body).toEqual({ status: 'in_progress' });
  });

  it('@TSK-FR-12 whole-card pointer drag reorders with anchors and announces the move', async () => {
    seedTaskRows(3);
    mockTasks.delayMs = 500;
    const user = userEvent.setup();
    await openTasks('/tasks?order=manual', client);
    const source = await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    const target = screen.getByRole('link', { name: 'Task 2' });
    const a = source.getBoundingClientRect();
    const b = target.getBoundingClientRect();
    await user.pointer({
      target: source,
      keys: '[MouseLeft>]',
      coords: { clientX: a.left + 5, clientY: a.top + 5 },
    });
    await user.pointer({ target: source, coords: { clientX: a.left + 15, clientY: a.top + 5 } });
    await waitFor(() => expect(screen.getByText('Picked up T-1')).toBeInTheDocument());
    await user.pointer({
      target,
      coords: { clientX: b.left + b.width / 2, clientY: b.top + b.height / 2 },
    });
    await user.pointer({
      target,
      keys: '[/MouseLeft]',
      coords: { clientX: b.left + b.width / 2, clientY: b.top + b.height / 2 },
    });
    await waitFor(
      () => {
        expect(mockTasks.writes).toHaveLength(1);
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.writes[0]?.body).toEqual({ status: 'todo', after: 'T-2', before: 'T-3' });
    expect(screen.getByText('Moved T-1 to To do')).toBeInTheDocument();
  });

  it('@TSK-FR-12 Shift+F10 opens movement and task actions without a drag handle', async () => {
    seedTaskRows(3);
    const user = userEvent.setup();
    await openTasks('/tasks?order=manual', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    document.getElementById('task-board-todo:T-1')?.focus();
    expect(screen.queryByRole('button', { name: 'Move T-1' })).toBeNull();
    await user.keyboard('{Shift>}{F10}{/Shift}');
    expect(await screen.findByRole('menuitem', { name: 'Open full page' })).toHaveAttribute(
      'href',
      '/tasks/T-1',
    );
    await user.click(screen.getByRole('menuitem', { name: 'Move down' }));
    await waitFor(
      () => {
        expect(mockTasks.writes).toHaveLength(1);
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.writes[0]?.body).toEqual({ status: 'todo', after: 'T-2', before: 'T-3' });
  });
});

describe('Tasks virtual list (B3, D24)', { timeout: 30_000 }, () => {
  it('@TSK-FR-30 renders a window of 450 rows, keeps group headers and the active row mounted, and J/K reaches row 450', async () => {
    seedTaskRows(450);
    const types = ['dev', 'ab', 'sales', 'mkt', 'infra'];
    for (const task of mockTasks.items.values())
      task.type = types[Math.floor((task.number - 1) / 90)] ?? 'dev';
    await openTasks('/tasks?view=list&group=type&order=manual', client);
    const grid = await waitFor(
      () => {
        const node = screen.queryByRole('grid', { name: 'Tasks' });
        if (!node) throw new Error(screen.getByRole('main').textContent);
        return node;
      },
      { timeout: 15_000 },
    );
    await waitFor(() => expect(grid).toHaveAttribute('data-virtualized', 'true'), {
      timeout: 15_000,
    });
    expect(grid.querySelectorAll('[data-task-key]').length).toBeLessThan(60);
    expect(within(grid).getByRole('heading', { name: 'Development 90' })).toBeVisible();
    const active = grid.getAttribute('aria-activedescendant');
    expect(active).toBe('task-list-dev:T-1');
    act(() => {
      grid.scrollTop = grid.scrollHeight;
      grid.dispatchEvent(new Event('scroll'));
    });
    await waitFor(() => expect(document.getElementById(active ?? '')).toBeInTheDocument(), {
      timeout: 15_000,
    });
    expect(
      await within(grid).findByRole('heading', { name: 'Infrastructure 90' }, { timeout: 15_000 }),
    ).toBeInTheDocument();
    grid.focus();
    // Individual events respect the shell's held-key and off-switch rules.
    // Synchronous act flushes each press's render and layout effects without a microtask hop per
    // press; the rAF focus restore is not needed to advance the active row.
    for (let n = 0; n < 449; n++)
      act(() => {
        grid.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }));
        grid.dispatchEvent(new KeyboardEvent('keyup', { key: 'j', bubbles: true }));
      });
    await waitFor(
      () => expect(grid).toHaveAttribute('aria-activedescendant', 'task-list-infra:T-450'),
      {
        timeout: 15_000,
      },
    );
    expect(document.getElementById('task-list-infra:T-450')).toBeInTheDocument();
    const user = userEvent.setup();
    await user.keyboard('k');
    expect(grid).toHaveAttribute('aria-activedescendant', 'task-list-infra:T-449');
    act(() => {
      grid.scrollTop = 0;
      grid.dispatchEvent(new Event('scroll'));
    });
    await waitFor(
      () => expect(document.getElementById('task-list-infra:T-449')).toBeInTheDocument(),
      {
        timeout: 15_000,
      },
    );
    // 449 separate key presses re-render the virtual list each time: about 13 s on a Mac and over
    // 30 s on a CI runner, so this journey gets its own budget.
  }, 120_000);

  it('@TSK-FR-30 appends flat pages and switches to virtual rows above 200', async () => {
    seedTaskRows(250);
    const user = userEvent.setup();
    await openTasks('/tasks?view=list&group=none', client);
    const grid = await screen.findByRole('grid', { name: 'Tasks' }, { timeout: 15_000 });
    await user.click(within(grid).getByRole('button', { name: 'Load more' }));
    await waitFor(
      () => {
        expect(grid.querySelectorAll('[data-task-key]')).toHaveLength(200);
      },
      { timeout: 15_000 },
    );
    await user.click(within(grid).getByRole('button', { name: 'Load more' }));
    await waitFor(() => expect(grid).toHaveAttribute('data-virtualized', 'true'), {
      timeout: 15_000,
    });
    expect(grid.querySelectorAll('[data-task-key]').length).toBeLessThan(60);
    expect(grid).toHaveAttribute('aria-rowcount', '252');
  });
});

const activeTask = () => document.querySelector('[data-task-key][data-active="true"]');

describe.each(['board', 'list'] as const)(
  'Task keyboard on %s (B5)',
  { timeout: 30_000 },
  (view) => {
    it('@TSK-FR-37 J/K and arrows rove focus; Escape clears selection; Enter opens the task', async () => {
      seedTaskRows(3);
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('j');
      expect(activeTask()).toHaveAttribute('data-task-key', 'T-2');
      expect(document.activeElement?.id).toBe(`task-${view}-todo:T-2`);
      await user.keyboard('k{ArrowDown}{ArrowUp}');
      expect(activeTask()).toHaveAttribute('data-task-key', 'T-1');
      expect(document.getElementById(`task-${view}-todo:T-2`)).toHaveAttribute('tabindex', '-1');
      await user.keyboard('{Escape}');
      expect(activeTask()).toBeNull();
      await user.keyboard('j{Enter}');
      await waitFor(
        () => {
          expect(router.state.location.pathname).toBe('/tasks');
          expect(router.state.location.search.peek).toBe('T-1');
        },
        { timeout: 15_000 },
      );
      const drawer = await screen.findByRole('dialog', { name: 'Task 1' }, { timeout: 15_000 });
      const title = await within(drawer).findByRole('heading', { name: 'Task 1' });
      await waitFor(() => expect(title).toHaveFocus());
    });

    it('@TSK-FR-37 Space opens the peek and returns focus when it closes', async () => {
      seedTaskRows(3);
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('j ');
      await waitFor(
        () => {
          expect(router.state.location.search.peek).toBe('T-2');
        },
        { timeout: 15_000 },
      );
      await screen.findByRole('dialog', undefined, { timeout: 15_000 });
      await user.keyboard('{Escape}');
      await waitFor(
        () => {
          expect(router.state.location.search.peek).toBeUndefined();
        },
        { timeout: 15_000 },
      );
      await waitFor(
        () => {
          expect(document.activeElement?.id).toBe(`task-${view}-todo:T-2`);
        },
        { timeout: 15_000 },
      );
    });

    it('@TSK-FR-37 status picker patches optimistically, Escape closes it before clearing the row', async () => {
      seedTaskRows(2);
      const user = userEvent.setup();
      await openTasks(`/tasks?view=${view}`, client);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('s');
      const picker = await screen.findByRole(
        'dialog',
        { name: 'Status for T-1' },
        { timeout: 15_000 },
      );
      await user.keyboard('j');
      expect(activeTask()).toHaveAttribute('data-task-key', 'T-1');
      await user.keyboard('{Escape}');
      await waitFor(() => expect(picker).not.toBeInTheDocument(), { timeout: 15_000 });
      expect(activeTask()).toHaveAttribute('data-task-key', 'T-1');
      await user.keyboard('s');
      mockTasks.delayMs = 400;
      await user.click(
        within(await screen.findByRole('dialog', undefined, { timeout: 15_000 })).getByRole(
          'button',
          { name: 'In progress' },
        ),
      );
      await waitFor(() => expect(activeTask()).toHaveAttribute('data-task-key', 'T-1'), {
        timeout: 15_000,
      });
      expect(mockTasks.items.get('T-1')?.status).toBe('todo');
      await waitFor(
        () => {
          expect(mockTasks.items.get('T-1')?.status).toBe('in_progress');
        },
        { timeout: 15_000 },
      );
      expect(mockTasks.writes[0]?.ifMatch).toBeNull();
      await user.keyboard('{Escape}');
      expect(activeTask()).toBeNull();
    });

    it('@TSK-FR-37 I assigns to me; C opens New task; slash focuses the filter without typing into it', async () => {
      seedTaskRows(2, { assignee_id: null });
      const user = userEvent.setup();
      await openTasks(`/tasks?view=${view}`, client);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('i');
      await waitFor(
        () => {
          expect(mockTasks.items.get('T-1')?.assignee_id).toBeTruthy();
        },
        { timeout: 15_000 },
      );
      await user.keyboard('/');
      expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveFocus();
      await user.keyboard('c');
      expect(screen.queryByRole('dialog')).toBeNull();
      await user.clear(screen.getByRole('textbox', { name: 'Filter tasks' }));
      (document.activeElement as HTMLElement).blur();
      await user.keyboard('c');
      await waitFor(
        () => {
          expect(screen.getByRole('dialog', { name: 'New task' })).toBeVisible();
        },
        { timeout: 15_000 },
      );
    });

    it('@TSK-FR-52 copies the key and ASCII branch name with command chords', async () => {
      seedTaskRows(2);
      const user = userEvent.setup();
      const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
      await openTasks(`/tasks?view=${view}`, client);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('{Meta>}.{/Meta}{Meta>}{Shift>}.{/Shift}{/Meta}{Meta>}>{/Meta}');
      expect(copy.mock.calls.map(([value]) => value)).toEqual(['T-1', 't-1/task-1', 't-1/task-1']);
      copy.mockRestore();
    });

    it('@TSK-FR-12 option arrows reorder only under manual status grouping and announce other modes', async () => {
      seedTaskRows(3);
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}&order=manual`, client);
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('{Alt>}{ArrowDown}{/Alt}');
      await waitFor(
        () => {
          expect(mockTasks.writes).toHaveLength(1);
        },
        { timeout: 15_000 },
      );
      expect(mockTasks.writes[0]?.body).toEqual({ status: 'todo', after: 'T-2', before: 'T-3' });
      await user.keyboard('{Alt>}{ArrowUp}{/Alt}');
      await waitFor(
        () => {
          expect(mockTasks.writes).toHaveLength(2);
        },
        { timeout: 15_000 },
      );
      await act(() => router.navigate({ to: '/tasks', search: { view, order: 'priority' } }));
      await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
      await user.keyboard('{Alt>}{ArrowDown}{/Alt}');
      expect(
        await screen.findByText('Reorder works in status groups with manual order', undefined, {
          timeout: 15_000,
        }),
      ).toBeVisible();
      expect(mockTasks.writes).toHaveLength(2);
    });
  },
);

describe('Task pickers and shortcut preferences (B5)', { timeout: 30_000 }, () => {
  it.each([
    ['p', 'Priority', 'High', { priority: 'high' }],
    ['a', 'Assignee', 'Unassigned', { assignee_id: null }],
    ['t', 'Type', 'Marketing', { type: 'mkt' }],
  ])('@TSK-FR-37 %s opens %s and patches a choice', async (keys, label, choice, body) => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard(keys);
    const picker = within(
      await screen.findByRole('dialog', { name: `${label} for T-1` }, { timeout: 15_000 }),
    );
    await user.click(await picker.findByRole('button', { name: choice }, { timeout: 15_000 }));
    await waitFor(
      () => {
        expect(mockTasks.writes[0]?.body).toEqual(body);
      },
      { timeout: 15_000 },
    );
  });

  it.each([
    ['wont_do', "Won't do"],
    ['duplicate', 'Duplicate'],
    ['obsolete', 'Obsolete'],
  ])('@TSK-FR-03 Canceled requires the reason %s', async (reason, label) => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('s');
    await user.click(
      within(await screen.findByRole('dialog', undefined, { timeout: 15_000 })).getByRole(
        'button',
        { name: 'Canceled' },
      ),
    );
    expect(mockTasks.writes).toHaveLength(0);
    await user.click(await screen.findByRole('button', { name: label }, { timeout: 15_000 }));
    await waitFor(
      () => {
        expect(mockTasks.writes[0]?.body).toEqual({ status: 'canceled', cancel_reason: reason });
      },
      { timeout: 15_000 },
    );
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.cancel_reason).toBe(reason);
      },
      { timeout: 15_000 },
    );
  });

  it('@TSK-FR-37 due and parent pickers support setting and clearing', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('d');
    const due = within(
      await screen.findByRole('dialog', { name: 'Due for T-1' }, { timeout: 15_000 }),
    );
    await user.type(due.getByLabelText('Due date'), '2026-11-02');
    await user.click(due.getByRole('button', { name: 'Apply' }));
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.due_date).toBe('2026-11-02');
      },
      { timeout: 15_000 },
    );
    await user.keyboard('{Shift>}p{/Shift}');
    const parent = within(
      await screen.findByRole('dialog', { name: 'Parent for T-1' }, { timeout: 15_000 }),
    );
    await user.type(parent.getByRole('textbox', { name: 'Find parent task' }), 'Task 2');
    await user.click(
      await parent.findByRole('button', { name: 'T-2 Task 2' }, { timeout: 15_000 }),
    );
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.parent).toBe('T-2');
      },
      { timeout: 15_000 },
    );
    await user.keyboard('d');
    await user.click(
      within(await screen.findByRole('dialog', undefined, { timeout: 15_000 })).getByRole(
        'button',
        { name: 'Clear due date' },
      ),
    );
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.due_date).toBeNull();
      },
      { timeout: 15_000 },
    );
    await user.keyboard('{Shift>}p{/Shift}');
    await user.click(
      within(await screen.findByRole('dialog', undefined, { timeout: 15_000 })).getByRole(
        'button',
        { name: 'No parent' },
      ),
    );
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.parent).toBeNull();
      },
      { timeout: 15_000 },
    );
  });

  it('@TSK-FR-37 tags overlay LabelRefs, create names, replace pending ids, and roll back on failure', async () => {
    seedTaskRows(2, { labels: [] });
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('l');
    const picker = within(
      await screen.findByRole('dialog', { name: 'Tags for T-1' }, { timeout: 15_000 }),
    );
    await user.type(picker.getByRole('combobox', { name: 'Tags' }), 'Launch');
    await user.click(await screen.findByRole('option', { name: 'Create tag "Launch"' }));
    mockTasks.delayMs = 400;
    await user.click(picker.getByRole('button', { name: 'Apply' }));
    expect(activeTask()).toHaveTextContent('Launch');
    expect(mockTasks.items.get('T-1')?.labels).toEqual([]);
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.labels[0]?.name).toBe('Launch');
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.items.get('T-1')?.labels[0]?.id).not.toMatch(/^pending:/);
    expect(mockTasks.writes[0]?.body).toEqual({ labels: ['Launch'] });
    await user.keyboard('l');
    const second = within(await screen.findByRole('dialog', undefined, { timeout: 15_000 }));
    await user.type(second.getByRole('combobox', { name: 'Tags' }), 'Refused');
    await user.click(await screen.findByRole('option', { name: 'Create tag "Refused"' }));
    mockTasks.failWrites = { status: 422, times: 1 };
    await user.click(second.getByRole('button', { name: 'Apply' }));
    expect(activeTask()).toHaveTextContent('Refused');
    await waitFor(() => expect(activeTask()).not.toHaveTextContent('Refused'), { timeout: 15_000 });
  });

  it('@TSK-FR-37 single-key off leaves only task chords enabled and help lists Tasks', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    await openTasks('/tasks?order=manual', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('?');
    const help = within(await screen.findByRole('dialog', undefined, { timeout: 15_000 }));
    expect(help.getByRole('heading', { name: 'Tasks' })).toBeVisible();
    expect(help.getByText('Copy branch name')).toBeVisible();
    await user.click(help.getByRole('switch', { name: 'Single-key shortcuts' }));
    await user.keyboard('{Escape}');
    await waitFor(
      () => {
        expect(screen.queryByRole('dialog')).toBeNull();
      },
      { timeout: 15_000 },
    );
    await user.keyboard('j{ArrowDown}{Enter}sc/');
    expect(activeTask()).toHaveAttribute('data-task-key', 'T-1');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).not.toHaveFocus();
    await user.keyboard('{Meta>}.{/Meta}{Alt>}{ArrowDown}{/Alt}');
    expect(copy).toHaveBeenCalledWith('T-1');
    await waitFor(
      () => {
        expect(mockTasks.writes).toHaveLength(1);
      },
      { timeout: 15_000 },
    );
    copy.mockRestore();
  });

  it('@TSK-FR-12 non-status list groups reject keyboard reordering under manual order', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks?view=list&group=type&order=manual', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('{Alt>}{ArrowUp}{/Alt}');
    expect(
      await screen.findByText('Reorder works in status groups with manual order', undefined, {
        timeout: 15_000,
      }),
    ).toBeVisible();
    expect(mockTasks.writes).toHaveLength(0);
  });
});

describe('Tasks live changes (B5)', { timeout: 30_000 }, () => {
  it('@TSK-FR-30 another client moves a card after a real change frame and debounced refetch', async () => {
    seedTaskRows(2);
    startTasksRealtime();
    await openTasks('/tasks', client);
    const column = await screen.findByRole('region', { name: 'To do' }, { timeout: 15_000 });
    expect(within(column).getByText('T-1')).toBeVisible();
    await waitFor(
      () => {
        expect(subscribedTopics()).toContain('collection:tasks');
      },
      { timeout: 15_000 },
    );
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing fixture');
    act(() => {
      Object.assign(task, {
        status: 'in_progress',
        status_category: 'started',
        version: task.version + 1,
      });
      commitChange(['entity:T-1', 'collection:tasks'], {
        ref: 'T-1',
        event_type: 'tasks.task.updated',
        fields: ['status'],
        version: task.version,
      });
    });
    expect(within(column).getByText('T-1')).toBeVisible();
    await waitFor(
      () =>
        expect(
          within(screen.getByRole('region', { name: 'In progress' })).getByText('T-1'),
        ).toBeVisible(),
      { timeout: 15_000 },
    );
    expect(within(column).queryByText('T-1')).toBeNull();
  });

  it('@TSK-FR-31 another client changes membership and the task leaves a filtered list', async () => {
    seedTaskRows(2);
    startTasksRealtime();
    await openTasks('/tasks?view=list&q=status:todo', client);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await waitFor(
      () => {
        expect(subscribedTopics()).toContain('collection:tasks');
      },
      { timeout: 15_000 },
    );
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing fixture');
    act(() => {
      Object.assign(task, {
        status: 'done',
        status_category: 'completed',
        version: task.version + 1,
      });
      commitChange(['entity:T-1', 'collection:tasks'], {
        ref: 'T-1',
        event_type: 'tasks.task.updated',
        fields: ['status'],
        version: task.version,
      });
    });
    await waitFor(
      () => {
        expect(screen.queryByRole('link', { name: 'Task 1' })).toBeNull();
      },
      { timeout: 15_000 },
    );
    expect(screen.getByRole('link', { name: 'Task 2' })).toBeVisible();
  });
});

describe('Tasks creation with the rich editor (B6, D25)', { timeout: 30_000 }, () => {
  it('@TSK-FR-01 edits a description and creates with Mod-Enter, then creates another task', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    await screen.findByRole('textbox', { name: 'Title' }, { timeout: 15_000 });
    const dialog = screen.getByRole('dialog', { name: 'New task' });
    const form = within(dialog);
    await user.type(form.getByRole('textbox', { name: 'Title' }), 'Review the trial flow');
    await user.click(form.getByRole('checkbox', { name: 'Create more' }));
    const description = await form.findByRole(
      'textbox',
      { name: 'Description' },
      { timeout: 15_000 },
    );
    await user.click(description);
    await user.keyboard(
      `{${editorMod}>}a{/${editorMod}}A short description{${editorMod}>}{Enter}{/${editorMod}}`,
    );
    await waitFor(
      () => {
        expect(mockTasks.writes).toHaveLength(1);
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.writes[0]?.body).toMatchObject({
      title: 'Review the trial flow',
      description_md: 'A short description\n',
    });
    await waitFor(
      () => {
        expect(form.queryByRole('alert')).toBeNull();
        expect(form.getByRole('textbox', { name: 'Title' })).toHaveValue('');
      },
      { timeout: 15_000 },
    );
    await user.click(form.getByRole('checkbox', { name: 'Create more' }));
    await user.type(form.getByRole('textbox', { name: 'Title' }), 'Check the second flow');
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(
      () => {
        expect(screen.queryByRole('dialog')).toBeNull();
      },
      { timeout: 15_000 },
    );
    expect(
      await screen.findByRole('link', { name: 'Check the second flow' }, { timeout: 15_000 }),
    ).toBeVisible();
    expect(mockTasks.writes[1]?.idempotencyKey).not.toBe(mockTasks.writes[0]?.idempotencyKey);
  });
});

/** A picker popover takes keys in its filter only once that has focus inside; Escape sooner reaches the page. */
async function pickerFocused() {
  await waitFor(
    () => {
      expect(document.activeElement?.closest('[data-slot="popover-content"]')).not.toBeNull();
    },
    { timeout: 15_000 },
  );
}

/** Page shortcuts and Escape reach the task again once a closing picker popover has left the page. */
async function pickerGone() {
  await waitFor(
    () => {
      expect(document.querySelector('[data-slot="popover-content"]')).toBeNull();
    },
    { timeout: 15_000 },
  );
}

/**
 * A closed picker returns focus to its trigger a moment after its popover has left the page. A key
 * pressed before that lands on the body, where page shortcuts do not reach the task and the next
 * picker never opens, so wait until focus sits on a real element outside any popover.
 */
async function focusReturned(scope: Element = document.body) {
  await waitFor(
    () => {
      const active = document.activeElement;
      expect(active).not.toBeNull();
      expect(active).not.toBe(document.body);
      expect(scope).toContainElement(active as HTMLElement);
      expect(active?.closest('[data-slot="popover-content"]')).toBeNull();
    },
    { timeout: 15_000 },
  );
}

describe('Task page keyboard and description (C1–C3)', { timeout: 30_000 }, () => {
  it('@TSK-FR-37 page property shortcuts work, picker Escape stays on the page, I assigns and copy chords use the task', async () => {
    seedTaskRows(2, { assignee_id: null });
    const user = userEvent.setup();
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    const { router } = await openTasks('/tasks/T-1', client);
    const panel = await screen.findByRole('region', { name: 'Task T-1' }, { timeout: 15_000 });
    panel.focus();
    await user.keyboard('s');
    const picker = await screen.findByRole('listbox', undefined, { timeout: 15_000 });
    await pickerFocused();
    await user.keyboard('{Escape}');
    await waitFor(() => expect(picker).not.toBeInTheDocument(), { timeout: 15_000 });
    await pickerGone();
    await focusReturned();
    expect(router.state.location.pathname).toBe('/tasks/T-1');
    await user.keyboard('s');
    await pickerFocused();
    await user.click(
      await screen.findByRole('option', { name: /^In progress/ }, { timeout: 15_000 }),
    );
    await pickerGone();
    await user.keyboard('i');
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.assignee_id).toBeTruthy();
      },
      { timeout: 15_000 },
    );
    expect(mockTasks.items.get('T-1')?.status).toBe('in_progress');
    await user.keyboard('{Meta>}.{/Meta}{Meta>}{Shift>}.{/Shift}{/Meta}');
    expect(copy.mock.calls.map(([value]) => value)).toEqual(['T-1', 't-1/task-1']);
    for (const key of ['p', 'a', 't', 'l', 'd', '{Shift>}p{/Shift}']) {
      await user.keyboard(key);
      await waitFor(
        () => {
          expect(document.querySelector('[data-slot="popover-content"]')).not.toBeNull();
        },
        { timeout: 15_000 },
      );
      await pickerFocused();
      await user.keyboard('{Escape}');
      await waitFor(
        () => {
          expect(document.querySelector('[data-slot="popover-content"]')).toBeNull();
        },
        { timeout: 15_000 },
      );
    }
  });

  it('@TSK-FR-07 edits the real description editor, saves with Mod-Enter, saves on outside click and cancels with Escape', async () => {
    seedTaskRows(1);
    const user = userEvent.setup();
    await openTasks('/tasks/T-1', client);
    await user.click(
      await screen.findByRole('button', { name: 'Edit description' }, { timeout: 15_000 }),
    );
    const editor = await screen.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 });
    await user.click(editor);
    await user.keyboard(
      `{${editorMod}>}a{/${editorMod}}A considered description{${editorMod}>}{Enter}{/${editorMod}}`,
    );
    await screen.findByRole('button', { name: 'Edit description' }, { timeout: 15_000 });
    expect(screen.getByRole('region', { name: 'Description' })).toHaveTextContent(
      'A considered description',
    );
    expect(mockTasks.items.get('T-1')?.description_rev).toBe(2);
    expect(mockTasks.writes[0]?.ifMatch).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Edit description' }));
    await user.click(
      await screen.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 }),
    );
    await user.keyboard(`{${editorMod}>}a{/${editorMod}}Blur saved description`);
    // Leaving the whole editing surface saves; there is no Save button.
    await user.click(document.body);
    await screen.findByRole('button', { name: 'Edit description' }, { timeout: 15_000 });
    expect(screen.getByRole('region', { name: 'Description' })).toHaveTextContent(
      'Blur saved description',
    );
    await user.click(screen.getByRole('button', { name: 'Edit description' }));
    await user.click(
      await screen.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 }),
    );
    await user.keyboard('Discard this{Escape}');
    await screen.findByRole('button', { name: 'Edit description' }, { timeout: 15_000 });
    expect(screen.getByRole('region', { name: 'Description' })).not.toHaveTextContent(
      'Discard this',
    );
    expect(mockTasks.writes).toHaveLength(2);
  });
});

describe.each(['/tasks', '/notes'])(
  'Task peek on %s (C1, C2, D17)',
  { timeout: 30_000 },
  (path) => {
    it('@TSK-FR-37 S and I work, Escape closes the picker first, and full-page navigation uses the same panel', async () => {
      seedTaskRows(2, { assignee_id: null });
      const user = userEvent.setup();
      const { router } = await openTasks(`${path}?peek=T-1`, client, true);
      const peek = await screen.findByRole('dialog', undefined, { timeout: 15_000 });
      await within(peek).findByRole('region', { name: 'Task T-1' }, { timeout: 15_000 });
      await user.keyboard('s');
      const picker = await screen.findByRole('listbox', undefined, { timeout: 15_000 });
      await pickerFocused();
      await user.keyboard('{Escape}');
      await waitFor(() => expect(picker).not.toBeInTheDocument(), { timeout: 15_000 });
      await pickerGone();
      await focusReturned(peek);
      expect(router.state.location.search.peek).toBe('T-1');
      await user.keyboard('s');
      await pickerFocused();
      await user.click(
        await screen.findByRole('option', { name: /^In progress/ }, { timeout: 15_000 }),
      );
      await pickerGone();
      await user.keyboard('i');
      await waitFor(
        () => {
          expect(mockTasks.items.get('T-1')?.assignee_id).toBeTruthy();
        },
        { timeout: 15_000 },
      );
      expect(mockTasks.items.get('T-1')?.status).toBe('in_progress');
      await user.click(within(peek).getByRole('link', { name: 'Open full page' }));
      await waitFor(
        () => {
          expect(router.state.location.pathname).toBe('/tasks/T-1');
        },
        { timeout: 15_000 },
      );
      expect(router.state.location.search.peek).toBeUndefined();
      expect(
        await screen.findByRole('region', { name: 'Task T-1' }, { timeout: 15_000 }),
      ).toBeVisible();
    });
  },
);

describe('Task triage keyboard (C5, D15)', { timeout: 30_000 }, () => {
  it.each([
    ['1', 'todo'],
    ['2', 'backlog'],
    ['d', 'canceled'],
  ] as const)(
    '@TSK-FR-24 %s acts on the active suggestion and uses an allowed command',
    async (key, status) => {
      const user = userEvent.setup();
      await openTasks('/tasks?builtin=suggested', client);
      const grid = await screen.findByRole(
        'grid',
        { name: 'Suggested tasks' },
        { timeout: 15_000 },
      );
      await within(grid).findAllByText('AI', undefined, { timeout: 15_000 });
      await user.keyboard('j');
      const row = grid.querySelector('[data-active="true"]');
      const taskKey = row?.getAttribute('data-task-key');
      expect(taskKey).toBeTruthy();
      await user.keyboard(key);
      await waitFor(
        () => {
          expect(mockTasks.items.get(taskKey ?? '')?.status).toBe(status);
        },
        { timeout: 15_000 },
      );
      expect(mockTasks.writes).toHaveLength(1);
      expect(mockTasks.writes[0]?.body).toEqual(key === 'd' ? { reason: 'dismissed' } : { status });
    },
  );

  it('@TSK-FR-24 M opens the merge picker and E opens the active suggestion page', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?builtin=suggested', client);
    const grid = await screen.findByRole('grid', { name: 'Suggested tasks' }, { timeout: 15_000 });
    await within(grid).findAllByText('AI', undefined, { timeout: 15_000 });
    grid.focus();
    const taskKey = grid.querySelector('[data-active="true"]')?.getAttribute('data-task-key');
    await user.keyboard('m');
    const dialog = await screen.findByRole(
      'dialog',
      { name: `Merge ${taskKey ?? ''} into…` },
      { timeout: 15_000 },
    );
    await user.keyboard('{Escape}');
    await waitFor(() => expect(dialog).not.toBeInTheDocument(), { timeout: 15_000 });
    await user.keyboard('e');
    await waitFor(
      () => {
        expect(router.state.location.pathname).toBe(`/tasks/${taskKey ?? ''}`);
      },
      { timeout: 15_000 },
    );
  });

  it('@TSK-FR-37 single-key off disables every triage key', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?builtin=suggested', client);
    const grid = await screen.findByRole('grid', { name: 'Suggested tasks' }, { timeout: 15_000 });
    await within(grid).findAllByText('AI', undefined, { timeout: 15_000 });
    await user.keyboard('?');
    await user.click(
      within(await screen.findByRole('dialog', undefined, { timeout: 15_000 })).getByRole(
        'switch',
        {
          name: 'Single-key shortcuts',
        },
      ),
    );
    await user.keyboard('{Escape}');
    await waitFor(
      () => {
        expect(screen.queryByRole('dialog')).toBeNull();
      },
      { timeout: 15_000 },
    );
    grid.focus();
    await user.keyboard('12mde');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(router.state.location.pathname).toBe('/tasks');
    expect(mockTasks.writes).toHaveLength(0);
  });
});

describe('Task page journeys (C6)', { timeout: 30_000 }, () => {
  it('@TSK-FR-37 closing a peek restores focus after a live move replaces the invoking card', async () => {
    seedTaskRows(2);
    startTasksRealtime();
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client, true);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    const card = document.getElementById('task-board-todo:T-1');
    card?.focus();
    await user.keyboard(' ');
    await screen.findByRole('dialog', undefined, { timeout: 15_000 });
    await waitFor(
      () => {
        expect(subscribedTopics()).toContain('collection:tasks');
      },
      { timeout: 15_000 },
    );
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing fixture');
    act(() => {
      Object.assign(task, { status: 'in_progress', version: task.version + 1 });
      commitChange(['entity:T-1', 'collection:tasks'], {
        ref: 'T-1',
        version: task.version,
        fields: ['status'],
      });
    });
    await waitFor(
      () => {
        const moved = document.getElementById('task-board-in_progress:T-1');
        expect(moved).toBeInTheDocument();
        expect(moved).not.toBe(card);
      },
      { timeout: 15_000 },
    );
    await user.keyboard('{Escape}');
    await waitFor(
      () => {
        expect(router.state.location.search.peek).toBeUndefined();
      },
      { timeout: 15_000 },
    );
    await waitFor(
      () => {
        expect(document.activeElement?.id).toBe('task-board-in_progress:T-1');
      },
      { timeout: 15_000 },
    );
  });

  it('@TSK-FR-37 Space peeks a card, a status change moves it, and Escape restores focus to it', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client, true);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    const card = document.getElementById('task-board-todo:T-1');
    card?.focus();
    await user.keyboard(' ');
    const peek = await screen.findByRole('dialog', undefined, { timeout: 15_000 });
    await within(peek).findByRole('region', { name: 'Task T-1' }, { timeout: 15_000 });
    await user.keyboard('s');
    await user.click(
      await screen.findByRole('option', { name: /^In progress/ }, { timeout: 15_000 }),
    );
    await waitFor(
      () => {
        expect(mockTasks.items.get('T-1')?.status).toBe('in_progress');
      },
      { timeout: 15_000 },
    );
    await pickerGone();
    await user.keyboard('{Escape}');
    await waitFor(
      () => {
        expect(router.state.location.search.peek).toBeUndefined();
      },
      { timeout: 15_000 },
    );
    const moved = within(screen.getByRole('region', { name: 'In progress' })).getByText('T-1');
    expect(moved).toBeVisible();
    await waitFor(
      () => {
        expect(document.activeElement?.id).toBe('task-board-in_progress:T-1');
      },
      { timeout: 15_000 },
    );
  });
});

describe('Task palette references and commands (D1, D2)', { timeout: 30_000 }, () => {
  it('@TSK-FR-13 typing T-1 shows its exact-ref row and Enter opens the task page', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client, true);
    await screen.findByRole('link', { name: 'Task 1' }, { timeout: 15_000 });
    await user.keyboard('{Meta>}k{/Meta}');
    const input = await screen.findByRole(
      'combobox',
      { name: 'Search or run a command' },
      { timeout: 15_000 },
    );
    await user.type(input, 'T-1');
    const row = await screen.findByRole('option', { name: /Task 1/ }, { timeout: 15_000 });
    expect(row.id).toContain('7265663a542d31');
    // The shell's exact-ref row shows the resolved title; a status glyph there is a shell follow-up.
    await user.keyboard('{Enter}');
    await waitFor(
      () => {
        expect(router.state.location.pathname).toBe('/tasks/T-1');
      },
      { timeout: 15_000 },
    );
    expect(
      await screen.findByRole('region', { name: 'Task T-1' }, { timeout: 15_000 }),
    ).toBeVisible();
  });

  it('@TSK-FR-01 the New task command opens the Tasks creation dialog', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/notes', client, true);
    await screen.findByRole('navigation', { name: 'Modules' }, { timeout: 15_000 });
    await user.keyboard('{Meta>}k{/Meta}');
    await user.type(
      await screen.findByRole('combobox', { name: 'Search or run a command' }, { timeout: 15_000 }),
      '>New task',
    );
    await user.click(
      await screen.findByRole('option', { name: /^New task Tasks$/ }, { timeout: 15_000 }),
    );
    await waitFor(
      () => {
        expect(screen.getByRole('dialog', { name: 'New task' })).toBeVisible();
      },
      { timeout: 15_000 },
    );
    expect(router.state.location.pathname).toBe('/tasks');
    expect(router.state.location.search.new).toBe(1);
  });
});
