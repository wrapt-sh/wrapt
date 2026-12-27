import { act, screen, waitFor, within } from '@testing-library/react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { startMockWorker, worker } from '@/mocks/browser';
import { mockTasks, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

beforeAll(() => startMockWorker());
afterAll(() => worker.stop());
let client: ReturnType<typeof tasksWorld>;
beforeEach(async () => {
  client = tasksWorld();
  await page.viewport(1440, 900);
});
afterEach(async () => {
  stopTasksWorld();
  await page.viewport(1440, 900);
});

describe('Task layout fidelity (T-F8)', { timeout: 30_000 }, () => {
  it('fills the viewport below the filters and grows with the available height', async () => {
    seedTaskRows(100);
    await openTasks('/tasks?view=list', client);
    const grid = await screen.findByRole('grid', { name: 'Tasks' });
    const filters = screen.getByRole('group', { name: 'Task types' }).parentElement;
    if (!filters) throw new Error('Missing task filters');
    await waitFor(() => {
      // The inset panel keeps its 8 px margin and 1 px border under the list, so the page itself
      // does not scroll.
      expect(grid.getBoundingClientRect().bottom).toBeCloseTo(window.innerHeight - 9, 0);
      expect(document.documentElement.scrollHeight).toBe(window.innerHeight);
      expect(grid.getBoundingClientRect().top - filters.getBoundingClientRect().bottom).toBe(14);
    });
    expect(getComputedStyle(grid).maxHeight).toBe('none');
    const height = grid.clientHeight;
    await page.viewport(1440, 1050);
    await waitFor(() => {
      expect(grid.clientHeight).toBe(height + 150);
    });
    await page.viewport(1440, 900);
    await waitFor(() => {
      expect(grid.clientHeight).toBe(height);
    });
    expect(grid.scrollHeight).toBeGreaterThan(grid.clientHeight);
    const header = within(grid).getByRole('heading', { name: 'To do 100' }).parentElement;
    act(() => {
      grid.scrollTop = 200;
      grid.dispatchEvent(new Event('scroll'));
    });
    expect(header?.getBoundingClientRect().top).toBeCloseTo(
      grid.getBoundingClientRect().top + 1,
      0,
    );
  });

  it.each(['light', 'dark'] as const)(
    '%s board cards keep the surface background at rest',
    async (theme) => {
      document.documentElement.dataset.theme = theme;
      seedTaskRows(3);
      await openTasks('/tasks', client);
      const link = await screen.findByRole('link', { name: 'Task 1' });
      const card = link.closest('[data-slot="kanban-card"]');
      if (!card) throw new Error('Missing task card');
      expect(card).toHaveClass('bg-surface');
      expect(card.className).not.toContain('bg-selected');
    },
  );
});

describe.each(['light', 'dark'] as const)('Task detail bounds in %s (T-F8)', (theme) => {
  it.each([
    ['drawer', 'T-1', 'Component'],
    ['page', 'T-1', 'Component'],
    ['drawer', 'T-2', 'Hypothesis'],
    ['page', 'T-2', 'Hypothesis'],
  ])(
    'keeps every %s control for %s inside the content box of the rail',
    async (surface, key, field) => {
      document.documentElement.dataset.theme = theme;
      const task = mockTasks.items.get(key);
      if (!task) throw new Error('Missing task fixture');
      const { unmount } = await openTasks(
        surface === 'drawer' ? `/tasks?peek=${key}` : `/tasks/${key}`,
        client,
        true,
      );
      const panel = await screen.findByRole('region', { name: `Task ${key}` });
      await within(panel).findByRole('textbox', { name: field });
      const body = panel.querySelector('[data-slot="task-rail"]');
      if (!body) throw new Error('Missing task rail');
      const rect = body.getBoundingClientRect();
      const style = getComputedStyle(body);
      const left = rect.left + parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft);
      const right =
        rect.right - parseFloat(style.borderRightWidth) - parseFloat(style.paddingRight);
      expect(parseFloat(style.paddingRight)).toBe(16);
      const details = within(panel).getByRole('region', { name: 'Details' });
      const controls = details.querySelectorAll(
        'input:not([aria-hidden="true"]):not([type="hidden"]), textarea, select, button',
      );
      expect(controls.length).toBeGreaterThan(2);
      for (const control of controls) {
        const bounds = control.getBoundingClientRect();
        // A field's hover ground starts 6 px before its text.
        expect(bounds.left, control.outerHTML).toBeGreaterThanOrEqual(left - 6.5);
        expect(bounds.right, control.outerHTML).toBeLessThanOrEqual(right + 0.5);
      }
      const properties = panel.querySelector<HTMLElement>('dl[aria-label="Task properties"]');
      if (!properties) throw new Error('Missing task properties');
      const visibility = within(properties).getByRole('button', { name: /^Set visibility:/ });
      // Below another value with an icon.
      const sibling = within(properties).getByRole('button', { name: /^Set priority:/ });
      expect(visibility.getBoundingClientRect().left).toBe(sibling.getBoundingClientRect().left);
      expect(getComputedStyle(visibility).paddingLeft).toBe(getComputedStyle(sibling).paddingLeft);
      unmount();
    },
    30_000,
  );
});
