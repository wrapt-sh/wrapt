import type { TaskPatch } from '@wrapt/api-client/platform';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { updateTask } from '@/mocks/tasks';
import {
  handlers,
  mockTasks,
  openTaskMenu,
  openTasks,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

/** Observe after React handles the click, then suppress jsdom's unimplemented navigation. */
function clickDefault(
  target: HTMLElement,
  init: MouseEventInit = {},
  type: 'click' | 'auxclick' = 'click',
) {
  let prevented: boolean | undefined;
  const observe = (event: MouseEvent) => {
    prevented = event.defaultPrevented;
    event.preventDefault();
  };
  document.addEventListener(type, observe, { once: true });
  try {
    fireEvent(
      target,
      new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, ...init }),
    );
    return prevented;
  } finally {
    document.removeEventListener(type, observe);
  }
}

describe('Task links preserve the document and write queue', { timeout: 15_000 }, () => {
  it.each(['board', 'list'] as const)(
    '%s menu Open full page prevents document navigation and changes the router location',
    async (view) => {
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      await openTaskMenu('T-1');
      const link = await screen.findByRole('menuitem', { name: 'Open full page' });
      expect(link).toHaveAttribute('href', '/tasks/T-1');
      expect(clickDefault(link)).toBe(true);
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/tasks/T-1');
      });
    },
  );

  it.each(['board', 'list'] as const)(
    '%s menu Enter on Open full page navigates in-app',
    async (view) => {
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      await openTaskMenu('T-1');
      const item = await screen.findByRole('menuitem', { name: 'Open full page' });
      act(() => {
        item.focus();
      });
      expect(item).toHaveFocus();
      await user.keyboard('{Enter}');
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/tasks/T-1');
      });
    },
  );

  it.each(['board', 'list'] as const)('%s menu Open still peeks on a plain click', async (view) => {
    const { router } = await openTasks(`/tasks?view=${view}`, client, true);
    await openTaskMenu('T-1');
    expect(clickDefault(await screen.findByRole('menuitem', { name: 'Open' }))).toBe(true);
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe('T-1');
    });
    expect(router.state.location.pathname).toBe('/tasks');
  });

  it.each(['board', 'list'] as const)(
    '%s task anchors leave modified and middle clicks to the browser',
    async (view) => {
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      const fixture = mockTasks.items.get('T-1');
      if (!fixture) throw new Error('Missing task fixture');
      for (const action of ['title', 'Open', 'Open full page']) {
        for (const init of [
          { metaKey: true },
          { ctrlKey: true },
          { shiftKey: true },
          { altKey: true },
          { button: 1 },
        ]) {
          if (action !== 'title') await openTaskMenu('T-1');
          const link = await screen.findByRole(action === 'title' ? 'link' : 'menuitem', {
            name: action === 'title' ? fixture.title : action,
          });
          expect(link).toHaveAttribute('href', '/tasks/T-1');
          expect(clickDefault(link, init, init.button === 1 ? 'auxclick' : 'click')).toBe(false);
          expect(router.state.location.pathname).toBe('/tasks');
          expect(router.state.location.search.peek).toBeUndefined();
          if (screen.queryByRole('menu')) await user.keyboard('{Escape}');
        }
      }
    },
  );

  it('sends a queued PATCH after opening the full page while the first PATCH is held', async () => {
    let releaseFirst: () => void = () => undefined;
    const firstResponse = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });
    const received: TaskPatch[] = [];
    server.use(
      http.patch('/api/v1/tasks/T-2', async ({ request }) => {
        const body = (await request.json()) as TaskPatch;
        received.push(body);
        if (received.length === 1) await firstResponse;
        return HttpResponse.json(updateTask('T-2', body));
      }),
    );
    const unload = vi.fn();
    window.addEventListener('beforeunload', unload);
    try {
      const user = userEvent.setup();
      const { router } = await openTasks('/tasks?peek=T-2', client, true);
      fireEvent.change(await screen.findByRole('textbox', { name: 'Hypothesis' }), {
        target: { value: 'A clearer flow' },
      });
      await waitFor(() => {
        expect(received).toEqual([{ custom: { hypothesis: 'A clearer flow' } }]);
      });
      const metric = screen.getByRole('textbox', { name: 'Primary metric' });
      fireEvent.change(metric, { target: { value: 'Trial activation' } });
      expect(metric).toHaveValue('Trial activation');
      expect(received).toHaveLength(1);
      await user.click(screen.getByRole('button', { name: 'Close' }));
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      await openTaskMenu('T-2');
      const prevented = clickDefault(
        await screen.findByRole('menuitem', { name: 'Open full page' }),
      );
      expect(prevented).toBe(true);
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/tasks/T-2');
      });
      expect(received).toHaveLength(1);
      expect(unload).not.toHaveBeenCalled();
      releaseFirst();
      await waitFor(() => {
        expect(received).toEqual([
          { custom: { hypothesis: 'A clearer flow' } },
          { custom: { primary_metric: 'Trial activation' } },
        ]);
      });
    } finally {
      releaseFirst();
      window.removeEventListener('beforeunload', unload);
    }
  });
});
