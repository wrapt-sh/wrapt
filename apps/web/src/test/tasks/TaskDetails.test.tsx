import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';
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

describe('Task details (C3)', { timeout: 15_000 }, () => {
  it('renders dev fields from the catalogue and persists select, multi-select and other values', async () => {
    await openTasks('/tasks/T-1', client);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('combobox', { name: 'Kind' }));
    await user.click(await screen.findByRole('option', { name: 'bug' }));
    await user.click(screen.getByRole('button', { name: 'Repositories: Add' }));
    await user.click(await screen.findByRole('checkbox', { name: 'web' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Other Repositories' }), {
      target: { value: 'worker' },
    });
    await user.click(screen.getByRole('button', { name: 'Add Repositories' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.custom).toMatchObject({
        kind: 'bug',
        repos: ['web', 'worker'],
      });
    });
    expect(
      await screen.findByRole('button', { name: 'Repositories: web worker', hidden: true }),
    ).toHaveTextContent('web worker');
    await user.keyboard('{Escape}');
    await user.click(await screen.findByText('Development', { selector: 'summary *' }));
    expect(screen.getByRole('combobox', { name: 'Kind', hidden: true })).not.toBeVisible();
  });

  it('renders ab requirements and line limits, accepts decimals and reports invalid text locally', async () => {
    const type = mockTasks.types.find((t) => t.key === 'ab');
    const hypothesis = type?.fields.find((f) => f.key === 'hypothesis');
    if (hypothesis) hypothesis.required = true;
    await openTasks('/tasks/T-2', client);
    const field = await screen.findByRole('textbox', { name: 'Hypothesis' });
    expect(field).toBeRequired();
    expect(field).toHaveAttribute('maxLength', '2000');
    const number = screen.getByRole('spinbutton', { name: 'Expected effect' });
    expect(number).toHaveAttribute('step', 'any');
    fireEvent.change(number, { target: { value: '2.5' } });
    await waitFor(() => {
      expect(mockTasks.items.get('T-2')?.custom.expected_effect).toBe(2.5);
    });
    const lines = screen.getByRole('textbox', { name: 'Guardrails' });
    fireEvent.change(lines, { target: { value: 'one\ntwo\nthree' } });
    expect(await screen.findByText('Use at most 2 lines.')).toBeVisible();
    expect(lines).toHaveValue('one\ntwo\nthree');
  });

  it('shows two different-key edits while queued and persists both as per-key merge patches', async () => {
    await openTasks('/tasks/T-2', client);
    const hypothesis = await screen.findByRole('textbox', { name: 'Hypothesis' });
    const metric = screen.getByRole('textbox', { name: 'Primary metric' });
    mockTasks.delayMs = 600;
    fireEvent.change(hypothesis, { target: { value: 'A clearer flow' } });
    fireEvent.change(metric, { target: { value: 'Trial activation' } });
    expect(hypothesis).toHaveValue('A clearer flow');
    expect(metric).toHaveValue('Trial activation');
    expect(mockTasks.items.get('T-2')?.custom).toEqual({});
    await waitFor(() => {
      expect(mockTasks.items.get('T-2')?.custom).toMatchObject({
        hypothesis: 'A clearer flow',
        primary_metric: 'Trial activation',
      });
    });
    expect(mockTasks.writes.map((w) => w.body)).toEqual([
      { custom: { hypothesis: 'A clearer flow' } },
      { custom: { primary_metric: 'Trial activation' } },
    ]);
  });

  it('shows a server 422 pointer under the field and keeps the attempted value', async () => {
    await openTasks('/tasks/T-1', client);
    const input = await screen.findByRole('textbox', { name: 'Component' });
    server.use(
      http.patch('/api/v1/tasks/T-1', () =>
        HttpResponse.json(
          {
            code: 'validation_failed',
            status: 422,
            errors: [
              { pointer: '/custom/component', message: 'Unknown component.', code: 'invalid' },
            ],
          },
          { status: 422 },
        ),
      ),
    );
    fireEvent.change(input, { target: { value: 'Workspace' } });
    const error = await screen.findByText('Unknown component.');
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(input).toHaveAttribute('aria-describedby', error.id);
    expect(input).toHaveValue('Workspace');
  });

  it('keeps a focused custom input during a remote update and offers the new value', async () => {
    await openTasks('/tasks/T-1', client);
    const input = await screen.findByRole('textbox', { name: 'Component' });
    const user = userEvent.setup();
    await user.click(input);
    Object.assign(mockTasks.items.get('T-1') ?? {}, {
      custom: { component: 'Remote component' },
      version: 2,
    });
    await act(() => client.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'tasks' }));
    expect(input).toHaveValue('');
    await user.click(
      await screen.findByRole('button', { name: 'Use new Component: Remote component' }),
    );
    expect(input).toHaveValue('Remote component');
  });
});
