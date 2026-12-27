import { QueryClientProvider } from '@tanstack/react-query';
import { RouterContextProvider } from '@tanstack/react-router';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { Suspense } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { MOCK_USERS } from '@/mocks/fixtures';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const tom = MOCK_USERS[1]?.user;
if (!tom) throw new Error('Missing directory fixture');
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

describe('Task directory labels', { timeout: 15_000 }, () => {
  it('resolves the assignee on a task hover card', async () => {
    seedTaskRows(1, { assignee_id: tom.id });
    const HoverCard = modules.find((module) => module.id === 'tasks')?.refs[0].HoverCard;
    if (!HoverCard) throw new Error('Missing task hover card');
    const { router } = await openTasks('/tasks', client, true);
    const card = render(
      <QueryClientProvider client={client}>
        <RouterContextProvider router={router}>
          <Suspense>
            <HoverCard refId="T-1" />
          </Suspense>
        </RouterContextProvider>
      </QueryClientProvider>,
    );
    expect(await within(card.container).findByText(tom.display_name)).toBeVisible();
    expect(card.container).not.toHaveTextContent(tom.id);
  });

  it('resolves a suggested assignee from the directory', async () => {
    await openTasks('/tasks/T-8', client, true);
    const suggestion = await screen.findByRole('region', { name: 'Suggestion' });
    expect(await within(suggestion).findByText(tom.display_name)).toBeVisible();
    expect(suggestion).not.toHaveTextContent(tom.id);
  });

  it('resolves a selected user field even when its person is absent from seen assignees', async () => {
    seedTaskRows(1, { custom: { reviewer: tom.id } });
    const type = mockTasks.types.find((type) => type.key === 'dev');
    if (!type) throw new Error('Missing task type');
    type.fields.push({
      id: 'reviewer',
      entity_type: 'task',
      key: 'reviewer',
      label: 'Reviewer',
      type: 'user',
      position: 10,
      options: {},
      rule: {},
      required: false,
      archived_at: null,
    });
    await openTasks('/tasks/T-1', client, true);
    const field = await screen.findByRole('combobox', { name: 'Reviewer' });
    expect(await within(field).findByText(tom.display_name)).toBeVisible();
    expect(field).not.toHaveTextContent(tom.id);
  });

  it('resolves names in the board assignee picker', async () => {
    seedTaskRows(1, { assignee_id: tom.id });
    const user = userEvent.setup();
    await openTasks('/tasks', client, true);
    await screen.findByRole('link', { name: 'Task 1' });
    await user.keyboard('a');
    const picker = await screen.findByRole('group', { name: 'Assignee' });
    expect(await within(picker).findByRole('button', { name: tom.display_name })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(picker).not.toHaveTextContent(tom.id);
    expect(picker).not.toHaveTextContent('Assigned');
  });

  it('resolves names in the page assignee picker', async () => {
    seedTaskRows(1, { assignee_id: tom.id });
    const user = userEvent.setup();
    await openTasks('/tasks/T-1', client, true);
    await user.click(
      await screen.findByRole('button', { name: `Set assignee: ${tom.display_name}` }),
    );
    const list = await screen.findByRole('listbox', { name: 'Assign to…' });
    expect(await within(list).findByRole('option', { name: tom.display_name })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(list).not.toHaveTextContent(tom.id);
  });
});
