import { render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import type { Task } from '../types';
import { TaskMade } from './TaskMade';

vi.mock('@/shell/people/PersonName', () => ({
  PersonName: ({ userId }: { userId: string }) => <>person {userId}</>,
}));
vi.mock('@/shell/people/sdk', async (original) => ({
  ...(await original<object>()),
  PersonName: ({ userId }: { userId: string }) => <>person {userId}</>,
}));

const made = (via: Task['created_by']['via']) => {
  const at = '2026-11-02T09:00:00Z';
  const created_by = { user_id: 'tom', via };
  const task = { created_at: at, updated_at: at, created_by } as Task;
  render(<TaskMade task={task} zone="UTC" />);
  return screen.getByText(/Created/).textContent;
};

it('names the person who made the task', () => {
  expect(made({ type: 'user', user_id: 'tom' })).toMatch(/by person tom$/);
});

it('names the plugin that made it, not its id', () => {
  const user_id = '00000000-0000-7000-8000-000000000001';
  const plugin = { type: 'integration', integration: 'plugin:web-analytics', user_id } as const;
  expect(made(plugin)).toMatch(/by Web analytics plugin$/);
});

it('names the person for whom a plugin made it', () => {
  const plugin = { type: 'integration', integration: 'plugin:meetings', user_id: 'tom' } as const;
  expect(made(plugin)).toMatch(/by Meetings plugin for person tom$/);
});
