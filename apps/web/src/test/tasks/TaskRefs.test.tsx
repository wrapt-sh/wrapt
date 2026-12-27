import { QueryClientProvider } from '@tanstack/react-query';
import { RouterContextProvider } from '@tanstack/react-router';
import { act, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { Suspense } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { modules } from '@/modules';
import { EntityChip, entityQuery } from '@/shell/sdk';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';
import { runAxe } from '@/test/axe';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  vi.useRealTimers();
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});
const tasks = modules.find((module) => module.id === 'tasks');

describe('Task reference surfaces (D1, D2)', { timeout: 15_000 }, () => {
  it('renders the T-1 EntityChip with its manifest status glyph', async () => {
    const Icon = tasks?.refs[0].ChipIcon;
    if (!Icon) throw new Error('Missing task chip glyph');
    const { router } = await openTasks('/tasks/T-1', client, true);
    await screen.findByRole('region', { name: 'Task T-1' });
    const chip = render(
      <QueryClientProvider client={client}>
        <RouterContextProvider router={router}>
          <EntityChip refId="T-1" title="Prepare the product demo" icon={<Icon status="todo" />} />
        </RouterContextProvider>
      </QueryClientProvider>,
    );
    expect(
      within(chip.container).getByRole('link', { name: /T-1 Prepare the product demo/ }),
    ).toHaveAttribute('href', '/r/T-1');
    expect(within(chip.container).getByRole('img', { name: 'To do' })).toBeVisible();
  });

  it('loads the hover card with title, status, priority, assignee, due and lock', async () => {
    // The card words a near due date relatively, so the clock is fixed (as the drawer test does).
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-10-24T10:30:00Z'));
    const HoverCard = tasks?.refs[0].HoverCard;
    if (!HoverCard) throw new Error('Missing task hover card');
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing task fixture');
    // Sixty days ahead in every zone, so the label is the date, never "Today" or "Tomorrow"; the
    // expected text uses dueLabel's own format, so the test does not depend on today's date.
    const due = new Date(Date.now() + 60 * 86_400_000).toISOString().slice(0, 10);
    const dueText = new Intl.DateTimeFormat('en-US', {
      month: 'short',
      day: 'numeric',
      timeZone: 'UTC',
    }).format(new Date(`${due}T00:00:00Z`));
    Object.assign(task, {
      visibility: 'restricted',
      principals: [task.assignee_id],
      due_date: due,
      priority: 'high',
    });
    const { router } = await openTasks('/tasks', client, true);
    const card = render(
      <QueryClientProvider client={client}>
        <RouterContextProvider router={router}>
          <Suspense fallback="Loading hover card…">
            <HoverCard refId="T-1" />
          </Suspense>
        </RouterContextProvider>
      </QueryClientProvider>,
    );
    const content = within(card.container);
    expect(await content.findByText(task.title)).toBeVisible();
    expect(content.getByRole('img', { name: 'To do' })).toBeVisible();
    expect(content.getByRole('img', { name: 'High' })).toBeVisible();
    expect(content.getByText('Me')).toBeVisible();
    expect(content.getByText(dueText)).toBeVisible();
    expect(await content.findByRole('img', { name: 'Restricted' })).toBeVisible();
    expect(await runAxe(card.container)).toEqual([]);
  });

  it('renders a highlighted search title, key and status from item.chip.status', async () => {
    const Row = tasks?.search.task;
    if (!Row) throw new Error('Missing task search row');
    const row = render(
      <Suspense>
        <Row
          item={{
            ref: 'T-1',
            kind: 'task',
            title: 'Prepare the product demo',
            highlights: { title: [[12, 19]], snippet: [] },
            chip: { status: 'in_review' },
          }}
        />
      </Suspense>,
    );
    expect(await row.findByText('T-1')).toBeVisible();
    expect(row.getByRole('img', { name: 'In review' })).toBeVisible();
    expect(row.container.querySelector('mark')).toHaveTextContent('product');
    expect(row.container).toHaveTextContent('Prepare the product demo');
  });

  it('makes T-1 unknown with the Tasks gate off', async () => {
    stopTasksWorld();
    client = tasksWorld([]);
    await openTasks('/notes', client, true);
    expect(entityQuery('T-1')).toBeUndefined();
    expect(screen.queryByRole('region', { name: 'Task T-1' })).toBeNull();
    await userEvent.setup().keyboard('{Meta>}k{/Meta}');
    const input = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await userEvent.setup().type(input, '>');
    expect(screen.queryByRole('option', { name: /New task|My tasks|Suggested tasks/ })).toBeNull();
  });

  it.each([403, 404])('shows the ref state wording for a %s page and peek read', async (status) => {
    server.use(
      http.get('/api/v1/tasks/T-1', () =>
        HttpResponse.json({ status, code: status === 403 ? 'forbidden' : 'not_found' }, { status }),
      ),
    );
    const { router } = await openTasks('/tasks/T-1', client, true);
    const heading = status === 403 ? 'T-1 · no access' : 'Not found';
    expect(await screen.findByRole('heading', { name: heading })).toBeInTheDocument();
    await act(() => router.navigate({ to: '/tasks', search: { peek: 'T-1' } }));
    const peek = await screen.findByRole('dialog');
    const state = await within(peek).findByRole('heading', { name: heading });
    expect(state.closest('section')).not.toHaveTextContent('Prepare the product demo');
  });
});
